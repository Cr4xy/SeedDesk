use super::*;

/// A request waiting its turn owns metadata only. No chooser ticket, launched
/// window, capture identifier, approval or descriptor exists at this stage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WaitingPortalQuestion {
    pub(super) broker_request: u64,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) parent: Option<u64>,
    pub(super) kind: WaitingQuestionKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum WaitingQuestionKind {
    Portal {
        call: portal::PolicyCall,
    },
    File {
        question: Box<WaitingFileQuestion>,
    },
    /// Confined asker's answer held during `chooser_walk`; skipped by the queue (blocks nothing,
    /// names no waiting app) until its card waits.
    Held {
        answer: Box<HeldAnswer>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WaitingFileQuestion {
    pub(super) request_handle: String,
    pub(super) request: portal::FileChooserRequest,
    pub(super) asker: FileQuestionAsker,
    pub(super) places: Vec<FileQuestionPlace>,
    pub(super) place_source_key: String,
    #[serde(default)]
    pub(super) selection_receipts: bool,
    pub(super) place_sources: Vec<FileQuestionPlaceSource>,
}

impl WaitingPortalQuestion {
    pub(super) fn request_handle(&self) -> &str {
        match &self.kind {
            WaitingQuestionKind::Portal { call } => question_handle(call).unwrap_or(""),
            WaitingQuestionKind::File { question } => &question.request_handle,
            WaitingQuestionKind::Held { answer } => &answer.request_handle,
        }
    }

    pub(super) fn held(&self) -> Option<&HeldAnswer> {
        match &self.kind {
            WaitingQuestionKind::Held { answer } => Some(answer),
            _ => None,
        }
    }

    pub(super) fn held_mut(&mut self) -> Option<&mut HeldAnswer> {
        match &mut self.kind {
            WaitingQuestionKind::Held { answer } => Some(answer),
            _ => None,
        }
    }

    pub(super) fn walking(&self) -> bool {
        self.held().is_some_and(HeldAnswer::walking)
    }

    pub(super) fn session(&self) -> Option<&str> {
        match &self.kind {
            WaitingQuestionKind::Portal {
                call: portal::PolicyCall::Start { session_handle, .. },
            } => Some(session_handle),
            _ => None,
        }
    }

    pub(super) fn refuse(&self, reason: portal::Refusal) -> DesktopAction {
        match &self.kind {
            WaitingQuestionKind::Portal { .. } => portal_refusal(self.broker_request, reason),
            WaitingQuestionKind::File { question } => {
                file_question_refused(question.asker, self.broker_request, reason)
            }
            WaitingQuestionKind::Held { answer } => {
                file_question_refused(answer.asker, self.broker_request, reason)
            }
        }
    }
}

fn question_handle(call: &portal::PolicyCall) -> Option<&str> {
    match call {
        portal::PolicyCall::ChooseFiles { request_handle, .. }
        | portal::PolicyCall::ChooseFilesPaged { request_handle, .. }
        | portal::PolicyCall::ChoosePrint { request_handle, .. }
        | portal::PolicyCall::Start { request_handle, .. }
        | portal::PolicyCall::Screenshot { request_handle, .. } => Some(request_handle),
        _ => None,
    }
}

/// True when an open dialog blocks queued questions; colour picks block from question to completion
/// because `validate_color_state` refuses a concurrent file chooser.
pub(super) fn portal_question_blocked(generation: &GenerationState) -> bool {
    generation.authentication.is_some()
        || generation.portal_wallpaper.is_some()
        || generation.portal_picker.is_some()
        || generation.portal_file_chooser.is_some()
        || generation.portal_print.is_some()
        || held_answer_shown(generation).is_some()
        || generation.portal_color.is_some()
}

fn held_answer_shown(generation: &GenerationState) -> Option<u64> {
    generation
        .portal_questions
        .iter()
        .find(|question| question.held().is_some_and(HeldAnswer::shown))
        .map(|question| question.broker_request)
}

pub(super) fn questions_waiting(generation: &GenerationState) -> bool {
    generation
        .portal_questions
        .iter()
        .any(|question| !question.walking())
}

/// How many ordinary questions wait, apart from held answers, which count
/// against the checks' own bound instead (`chooser_checks_standing`).
fn ordinary_questions_waiting(generation: &GenerationState) -> usize {
    generation
        .portal_questions
        .iter()
        .filter(|question| question.held().is_none())
        .count()
}

/// Whether a question would put the share picker up while a still of the
/// desktop is held (`still_holds_questions`). One answered from what the
/// person chose to remember shows no picker and does not wait.
fn waits_for_capture(
    state: &DesktopState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    call: &portal::PolicyCall,
) -> bool {
    let generation = generation_state(state);
    still_holds_questions(&generation)
        && match call {
            portal::PolicyCall::Screenshot { .. } => true,
            portal::PolicyCall::Start { session_handle, .. } => !start_shares_remembered(
                state,
                &generation,
                application_id,
                application_instance,
                origin,
                session_handle,
            ),
            _ => false,
        }
}

fn next_waits_for_capture(state: &DesktopState) -> bool {
    generation_state(state)
        .portal_questions
        .iter()
        .find(|question| !question.walking())
        .is_some_and(|question| match &question.kind {
            WaitingQuestionKind::Portal { call } => waits_for_capture(
                state,
                &question.application_id,
                question.application_instance,
                &question.origin,
                call,
            ),
            WaitingQuestionKind::File { .. } | WaitingQuestionKind::Held { .. } => false,
        })
}

fn visible_question(generation: &GenerationState) -> Option<u64> {
    generation
        .portal_picker
        .as_ref()
        .map(|q| q.broker_request)
        .or_else(|| generation.portal_print.as_ref().map(|q| q.broker_request))
        .or_else(|| {
            generation
                .portal_file_chooser
                .as_ref()
                .map(|q| q.broker_request)
        })
        .or_else(|| {
            generation
                .portal_wallpaper
                .as_ref()
                .map(|q| q.broker_request)
        })
        .or_else(|| held_answer_shown(generation))
}

fn question_parent(
    state: &DesktopState,
    application: &str,
    instance: DesktopApplicationInstance,
    kind: &WaitingQuestionKind,
) -> Result<Option<u64>, portal::Refusal> {
    match kind {
        WaitingQuestionKind::Portal {
            call: portal::PolicyCall::ChoosePrint { request, .. },
        } => print_parent_for_request(state, application, instance, &request.parent_window),
        WaitingQuestionKind::Portal {
            call:
                portal::PolicyCall::ChooseFiles { request, .. }
                | portal::PolicyCall::ChooseFilesPaged { request, .. },
        } => parent_for_request(state, application, instance, &request.parent_window),
        WaitingQuestionKind::File { question } => file_question_parent(
            state,
            application,
            instance,
            &question.request,
            question.asker,
        ),
        _ => Ok(None),
    }
}

fn valid_question_kind(kind: &WaitingQuestionKind) -> bool {
    if !serde_json::to_vec(kind).is_ok_and(|bytes| {
        bytes.len() <= seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
    }) {
        return false;
    }
    match kind {
        WaitingQuestionKind::Portal { call } => question_handle(call).is_some_and(|handle| {
            valid_portal_handle(handle, "request")
                && match call {
                    portal::PolicyCall::ChooseFiles {
                        request_handle,
                        request,
                    }
                    | portal::PolicyCall::ChooseFilesPaged {
                        request_handle,
                        request,
                    } => {
                        valid_portal_file_question_handle(request_handle)
                            && valid_policy_file_chooser_request(request)
                    }
                    portal::PolicyCall::ChoosePrint { request, .. } => valid_print_request(request),
                    portal::PolicyCall::Start { session_handle, .. } => {
                        valid_portal_handle(session_handle, "session")
                    }
                    portal::PolicyCall::Screenshot { target, .. } => {
                        matches!(*target, 0 | portal::SOURCE_MONITOR | portal::SOURCE_WINDOW)
                    }
                    _ => false,
                }
        }),
        WaitingQuestionKind::Held { .. } => true,
        WaitingQuestionKind::File { question } => {
            valid_policy_file_chooser_request(&question.request)
                && valid_file_question_places(&question.places)
                && valid_place_sources(&question.place_sources, question.places.len())
                && match question.asker {
                    FileQuestionAsker::Mutator => {
                        question.request_handle == MUTATOR_SAVE_QUESTION_HANDLE
                            && question.request.kind == portal::FileChooserKind::SaveFile
                            && question.places.is_empty()
                            && question.place_source_key.is_empty()
                            && question.place_sources.is_empty()
                            && !question.selection_receipts
                    }
                    FileQuestionAsker::Application => {
                        question.request_handle == APPLICATION_QUESTION_HANDLE
                            && (!question.selection_receipts
                                || (matches!(
                                    question.request.kind,
                                    portal::FileChooserKind::OpenFile { .. }
                                ) && bounded_text(&question.place_source_key, false)))
                            && (question.place_sources.is_empty()
                                || bounded_text(&question.place_source_key, false))
                            && !matches!(
                                question.request.kind,
                                portal::FileChooserKind::SaveFiles { .. }
                            )
                    }
                    _ => false,
                }
        }
    }
}

fn session_ready(generation: &GenerationState, pending: &WaitingPortalQuestion) -> bool {
    pending.session().is_none_or(|handle| {
        generation.portal_sessions.iter().any(|session| {
            session.handle == handle
                && session.application_id == pending.application_id
                && session.application_instance == pending.application_instance
                && !session.start_attempted
                && session
                    .remote
                    .as_ref()
                    .is_none_or(|remote| remote.devices.is_some())
                && (session.selection.is_some() || session.remote.is_some())
        })
    })
}

fn enqueue_question(
    state: &mut DesktopState,
    mut question: WaitingPortalQuestion,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    if generation.locked() {
        return question.refuse(portal::Refusal::Locked);
    }
    // A picker requested during authentication is refused, never deferred to
    // appear when the credential prompt ends.
    if generation.authentication.is_some() {
        return question.refuse(portal::Refusal::Limit);
    }
    if !valid_question_kind(&question.kind) || !question.origin.is_bounded() {
        return question.refuse(portal::Refusal::InvalidArgument);
    }
    if portal_request_handle_in_use(
        &generation,
        question.application_instance,
        question.request_handle(),
    ) {
        return question.refuse(match &question.kind {
            WaitingQuestionKind::File { .. } | WaitingQuestionKind::Held { .. } => {
                portal::Refusal::Limit
            }
            WaitingQuestionKind::Portal { .. } => portal::Refusal::InvalidArgument,
        });
    }
    if !session_ready(&generation, &question)
        || question.session().is_some_and(|session| {
            generation.portal_questions.iter().any(|q| {
                q.application_instance == question.application_instance
                    && q.session() == Some(session)
            })
        })
    {
        return question.refuse(portal::Refusal::InvalidState);
    }
    // The visible question and all waiting questions share the existing finite
    // interactive budget.
    if ordinary_questions_waiting(&generation) >= portal::MAX_PORTAL_REQUESTS - 1 {
        return question.refuse(portal::Refusal::Limit);
    }
    question.parent = match question_parent(
        state,
        &question.application_id,
        question.application_instance,
        &question.kind,
    ) {
        Ok(parent) => parent,
        Err(reason) => return question.refuse(reason),
    };
    generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
    let application = question.application_id.clone();
    generation.portal_questions.push(question);
    write_generation_state(state, generation);
    // An app waiting on a file question takes no input, and the blocking question may sit behind
    // the active window; notify and surface it so the app does not appear frozen.
    show_standing_question(state, &application, true);
    DesktopAction::None
}

pub(super) const QUESTION_WAITING_NOTICE_MICROS: u64 = 4 * MICROS_PER_SECOND;

/// File Explorer's window for the file question standing now, once it is on
/// the screen. Every other question is drawn by the desktop over everything
/// and needs no bringing forward.
fn standing_question_window(state: &DesktopState) -> Option<u64> {
    let instance = generation_state(state)
        .portal_file_chooser
        .as_ref()?
        .window?;
    state
        .windows
        .iter()
        .rev()
        .find(|window| window.mapped && is_question_window(window, instance))
        .map(|window| window.id)
}

/// Notifies that `application` waits on the active question and raises it when `bring_forward` is
/// set; if on another desktop or behind the lock, marks it for attention instead.
fn show_standing_question(state: &mut DesktopState, application: &str, bring_forward: bool) {
    // One that only waits for a capture to end has no question in its way.
    if !portal_question_blocked(&generation_state(state)) {
        return;
    }
    if bring_forward {
        if let Some(window) = standing_question_window(state) {
            activate_window(state, window);
        }
    }
    show_feedback(
        state,
        FeedbackKind::QuestionWaiting {
            application: application.to_owned(),
        },
    );
}

/// The app with a question still waiting its turn that `window` belongs to.
/// The Mutator goes on working while its own question waits, so it is never
/// one of them.
fn waiting_application_of(state: &DesktopState, window: u64) -> Option<String> {
    let instance = state
        .windows
        .iter()
        .find(|candidate| candidate.id == window)?
        .application_instance?;
    generation_state(state)
        .portal_questions
        .iter()
        .find(|question| {
            question.application_instance == instance
                && question.application_id != MUTATOR_APPLICATION_ID
                && !question.walking()
        })
        .map(|question| question.application_id.clone())
}

/// A press into the content of a window whose app waits for its question
/// reaches an app that will not react to it. The desktop says why again and
/// brings the question standing in the way to the front.
pub(super) fn remind_waiting_question_pressed(state: &mut DesktopState, window: u64) {
    if let Some(application) = waiting_application_of(state, window) {
        show_standing_question(state, &application, true);
    }
}

/// Keep focus on the app so mid-word typing does not leak into the blocking question.
pub(super) fn remind_waiting_question_typed(state: &mut DesktopState) {
    if let Some(application) = state
        .focused_window
        .and_then(|window| waiting_application_of(state, window))
    {
        show_standing_question(state, &application, false);
    }
}

pub(super) fn question_waiting_label(application: &str) -> String {
    match waiting_application_name(application) {
        Some(name) => ui_format(
            "{app} is waiting until you answer the open question",
            &[("app", &name)],
        ),
        None => ui_static("An app is waiting until you answer the open question").to_owned(),
    }
}

fn waiting_application_name(application: &str) -> Option<String> {
    if let Some(identity) = application.strip_prefix("desktop:") {
        let name = program::describe(identity).name.clone();
        return (!name.is_empty() && name != identity).then_some(name);
    }
    catalog_applications()
        .iter()
        .find(|app| app.id == application)
        .map(catalog_title)
        .or_else(|| {
            own_menu_applications()
                .find(|(app, _)| app.application_id == application)
                .map(|(app, _)| app.label.to_owned())
        })
        .filter(|name| !name.is_empty())
}

pub(super) fn queue_portal_question(
    state: &mut DesktopState,
    broker_request: u64,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    call: &portal::PolicyCall,
    descriptor: bool,
) -> Option<DesktopAction> {
    if question_handle(call).is_none()
        || (!portal_question_blocked(&generation_state(state))
            && !questions_waiting(&generation_state(state))
            && !waits_for_capture(state, application_id, application_instance, origin, call))
    {
        return None;
    }
    if descriptor {
        return Some(portal_refusal(
            broker_request,
            portal::Refusal::InvalidArgument,
        ));
    }
    Some(enqueue_question(
        state,
        WaitingPortalQuestion {
            broker_request,
            application_id: application_id.to_owned(),
            application_instance,
            origin: origin.clone(),
            parent: None,
            kind: WaitingQuestionKind::Portal { call: call.clone() },
        },
    ))
}

pub(super) fn queue_file_question(
    state: &mut DesktopState,
    broker_request: u64,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    question: WaitingFileQuestion,
) -> Option<DesktopAction> {
    if !portal_question_blocked(&generation_state(state))
        && !questions_waiting(&generation_state(state))
    {
        return None;
    }
    Some(enqueue_question(
        state,
        WaitingPortalQuestion {
            broker_request,
            application_id: application_id.to_owned(),
            application_instance,
            origin: origin.clone(),
            parent: None,
            kind: WaitingQuestionKind::File {
                question: Box::new(question),
            },
        },
    ))
}

/// Called once at the end of an input/event response, after all withdrawals.
/// A blocked queue does no I/O, preparation or state writes. Failed heads are
/// retired within the same bounded pass; at most one question becomes visible.
pub(super) fn advance_portal_questions(state: &mut DesktopState) -> Option<DesktopAction> {
    if !questions_waiting(&generation_state(state))
        || generation_state(state).locked()
        || portal_question_blocked(&generation_state(state))
        || next_waits_for_capture(state)
    {
        return None;
    }
    let mut actions = Vec::new();
    for _ in 0..portal::MAX_PORTAL_REQUESTS {
        if next_waits_for_capture(state) {
            break;
        }
        let mut generation = owned_generation_state(state);
        if portal_question_blocked(&generation) {
            break;
        }
        let Some(index) = generation
            .portal_questions
            .iter()
            .position(|question| !question.walking())
        else {
            break;
        };
        // A held answer whose card waits goes on screen as that card and
        // stays in the queue until the person answers it.
        if let Some(held) = generation.portal_questions[index].held_mut() {
            let HeldPhase::Waiting {
                links,
                own_files_more,
                own_files_strongest,
            } = &held.phase
            else {
                unreachable!("a held answer on screen blocks the queue");
            };
            held.phase = HeldPhase::Shown {
                links: links.clone(),
                own_files_more: *own_files_more,
                own_files_strongest: own_files_strongest.clone(),
            };
            write_generation_state(state, generation);
            break;
        }
        let question = generation.portal_questions.remove(index);
        let current = session_ready(&generation, &question);
        write_generation_state(state, generation);
        if !current {
            actions.push(question.refuse(portal::Refusal::InvalidState));
            continue;
        }
        let native_file = matches!(&question.kind, WaitingQuestionKind::File { question } if question.asker == FileQuestionAsker::Application);
        let parent_live = question.parent.is_none_or(|parent| {
            state.windows.iter().any(|window| {
                window.id == parent
                    && window.application_id.as_deref() == Some(question.application_id.as_str())
                    && window.application_instance == Some(question.application_instance)
            })
        });
        if !parent_live
            || (!native_file
                && question_parent(
                    state,
                    &question.application_id,
                    question.application_instance,
                    &question.kind,
                ) != Ok(question.parent))
        {
            actions.push(question.refuse(portal::Refusal::SourceGone));
            continue;
        }
        let request = question.broker_request;
        actions.push(match question.kind {
            WaitingQuestionKind::Portal { call } => handle_portal_service_request_now(
                state,
                request,
                question.application_id,
                question.application_instance,
                question.origin,
                portal::encode_policy_call(call).expect("validated queued portal metadata"),
                false,
            ),
            WaitingQuestionKind::File { question: file } => start_waiting_file_question(
                state,
                request,
                question.application_id,
                question.application_instance,
                question.origin,
                *file,
                question.parent,
            ),
            WaitingQuestionKind::Held { .. } => unreachable!("a held answer never leaves here"),
        });
        if visible_question(&generation_state(state)) == Some(request) {
            break;
        }
    }
    Some(desktop_actions(actions))
}

fn start_waiting_file_question(
    state: &mut DesktopState,
    broker_request: u64,
    application_id: String,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    file: WaitingFileQuestion,
    parent: Option<u64>,
) -> DesktopAction {
    match begin_portal_file_chooser_at(
        state,
        FileChooserStart {
            broker_request,
            request_handle: file.request_handle,
            application_id,
            application_instance,
            origin,
            request: file.request,
            asker: file.asker,
            places: file.places,
        },
        parent,
    ) {
        Ok((mut chooser, launch)) => {
            chooser.place_source_key = file.place_source_key;
            chooser.selection_receipts = file.selection_receipts;
            if let Err(reason) = validate_file_chooser_question(state, &chooser) {
                return file_question_refused(file.asker, broker_request, reason);
            }
            chooser.place_sources = file.place_sources;
            let ready = (!chooser.place_sources.is_empty()).then(|| {
                DesktopAction::SendDesktopServiceEvent {
                    request: broker_request,
                    body: serde_json::to_vec(&FileQuestionServiceReply::Ready {
                        version: FILE_QUESTION_SERVICE_VERSION,
                    })
                    .expect("serialize place ready"),
                }
            });
            update_generation_state(state, |generation| {
                generation.portal_file_chooser = Some(chooser)
            });
            ready.map_or(launch.clone(), |ready| desktop_actions([ready, launch]))
        }
        Err(reason) => file_question_refused(file.asker, broker_request, reason),
    }
}

pub(super) fn remember_promoted_question_launches(
    state: &mut DesktopState,
    action: &DesktopAction,
    already_remembered: Option<u64>,
) {
    let chooser = generation_state(state).portal_file_chooser.clone();
    if let Some(chooser) = chooser.filter(|chooser| {
        already_remembered != Some(chooser.broker_request)
            && service_request_is_in_use(state, chooser.application_instance)
    }) {
        remember_service_launches(state, chooser.broker_request, action);
    }
}

pub(super) fn validate_waiting_questions(
    state: &DesktopState,
    generation: &GenerationState,
) -> Result<()> {
    // Ordinary questions keep their own bound. Held answers and a pending
    // check count against the checks' bound, the count a pick is checked
    // against, so every state this desktop makes is accepted.
    if ordinary_questions_waiting(generation) >= portal::MAX_PORTAL_REQUESTS
        || chooser_checks_standing(generation) > MAX_CHOOSER_CHECKS
        || generation
            .portal_questions
            .iter()
            .filter(|question| question.held().is_some_and(HeldAnswer::shown))
            .count()
            > 1
        || (generation.locked() && !generation.portal_questions.is_empty())
    {
        bail!("invalid waiting question bound or lock state");
    }
    let mut requests = BTreeSet::new();
    let mut handles = BTreeSet::new();
    let mut sessions = BTreeSet::new();
    for question in &generation.portal_questions {
        let valid_instance = match question.application_instance {
            DesktopApplicationInstance::Launch { serial } => serial != 0,
            DesktopApplicationInstance::Process { pid, .. } => pid != 0,
        };
        // The held answer on screen is the one entry that may be the
        // visible question.
        let shown = question.held().is_some_and(HeldAnswer::shown);
        if question.broker_request == 0
            || !requests.insert(question.broker_request)
            || (visible_question(generation) == Some(question.broker_request)) != shown
            || generation
                .portal_pending
                .iter()
                .any(|pending| pending.broker_request == question.broker_request)
            || generation
                .portal_file_chooser
                .as_ref()
                .is_some_and(|chooser| {
                    chooser.acquiring == Some(question.broker_request)
                        || chooser.confirming == Some(question.broker_request)
                })
            || question.application_id.is_empty()
            || question.application_id.len() > 256
            || question.application_id.chars().any(char::is_control)
            || !valid_instance
            || !question.origin.is_bounded()
            || !valid_question_kind(&question.kind)
            || match &question.kind {
                WaitingQuestionKind::File { question: file } => match file.asker {
                    FileQuestionAsker::Mutator => question.application_id != MUTATOR_APPLICATION_ID,
                    FileQuestionAsker::Application => {
                        question.application_id == MUTATOR_APPLICATION_ID
                    }
                    _ => true,
                },
                WaitingQuestionKind::Held { answer } => !answer.valid(&question.application_id),
                WaitingQuestionKind::Portal { .. } => false,
            }
            || question.parent == Some(0)
            || !handles.insert((question.application_instance, question.request_handle()))
            || !session_ready(generation, question)
            || question
                .session()
                .is_some_and(|session| !sessions.insert((question.application_instance, session)))
            || question.parent.is_some_and(|id| {
                state.windows.iter().any(|window| {
                    window.id == id
                        && (window.application_id.as_deref()
                            != Some(question.application_id.as_str())
                            || window.application_instance != Some(question.application_instance))
                })
            })
        {
            bail!("invalid waiting question metadata or ownership");
        }
    }
    Ok(())
}

// Applies `consent_settle` settling from on-screen state (uncovered desktop-drawn card, or file
// dialog appearance/keyboard focus); reload starts a fresh local arrival.
// Keys already held or begun during arrival stay swallowed through release, and an active typing
// run extends settling until a pause.
#[derive(Default)]
struct QuestionInput {
    /// The question the held keys were last matched against.
    request: u64,
    held: BTreeSet<u32>,
    blocked: BTreeSet<u32>,
    armed: Option<ArmedQuestion>,
    last_key_press: Option<Instant>,
    last_press: Option<LastPress>,
    /// Pointer buttons whose press was held off a settling file dialog
    /// window; their release is swallowed too.
    window_buttons: BTreeSet<u32>,
}

#[derive(Clone, Copy, Debug)]
struct ArmedQuestion {
    request: u64,
    /// The arming came while the person was typing: every key the question
    /// swallows restarts its settle until a pause of a full settle.
    in_run: bool,
    file: Option<FileQuestionLook>,
}

#[derive(Clone, Copy, Debug, Default)]
struct FileQuestionLook {
    shown: bool,
    keyboard: bool,
    /// The focused one, and whether it was mapped and shown.
    focused: Option<(u64, bool)>,
    /// One of its windows has appeared since the question was claimed.
    appeared: bool,
    /// The person's own press inside one of its windows, after its settle,
    /// moved the keyboard there: that keyboard entry arms nothing.
    clicked_in: bool,
}

/// Whether a press could have opened a file dialog itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PressKind {
    /// A click, or a key with Ctrl, Alt or Super held, or F1-F24 alone.
    Trigger,
    /// Typing, Enter, Space, arrows, a press nowhere in particular.
    Other,
}

#[derive(Clone, Debug)]
struct LastPress {
    at: Instant,
    kind: PressKind,
    application_id: Option<String>,
    application_instance: Option<DesktopApplicationInstance>,
}

/// How long after the person's click or shortcut in the asking program a file
/// dialog that appears counts as the one they opened.
pub(super) const FILE_DIALOG_TRIGGER_WINDOW: Duration = Duration::from_secs(3);

thread_local! {
    static QUESTION_INPUT: RefCell<QuestionInput> = RefCell::new(QuestionInput::default());
}
#[cfg(test)]
pub(super) fn reset_question_input_for_test() {
    QUESTION_INPUT.with(|input| *input.borrow_mut() = QuestionInput::default());
    forget_question(SettlingPanel::PortalQuestion, |_| true);
}

fn typing_now(input: &QuestionInput) -> bool {
    input.last_key_press.is_some_and(|at| {
        keyboard_now()
            .checked_duration_since(at)
            .is_some_and(|since| since < BAR_SETTLE)
    })
}

/// Starts `request`'s settle afresh. Keys already down stay fenced through
/// their release, and a typing run under way keeps the settle running.
fn arm_question(input: &mut QuestionInput, request: u64) {
    forget_question(SettlingPanel::PortalQuestion, |_| true);
    let _ = settle_wait(SettlingPanel::PortalQuestion, Some((0, request)));
    let in_run = typing_now(input);
    if let Some(armed) = input.armed.as_mut() {
        armed.in_run = in_run;
    }
    input.request = request;
    input.blocked = input.held.clone();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrivingKind {
    /// The share, screenshot or remote picker, print, the wallpaper card or a
    /// held answer's link card: drawn by the desktop over everything.
    Drawn,
    /// File Explorer's window answering a file question.
    File,
}

/// The desktop-drawn question shown uncovered, if any. A card over a
/// question leaves its request unchanged, so being covered is read from the
/// layers in front of it.
fn shown_drawn_question(state: &DesktopState, generation: &GenerationState) -> Option<u64> {
    if generation.portal_file_chooser.is_some() {
        return None;
    }
    let request = visible_question(generation)?;
    if generation.widget_picker.is_some() {
        return None;
    }
    let front = ModalLayer::active_protected(state, generation);
    let uncovered = if generation.portal_picker.is_some() {
        front == Some(ModalLayer::PortalPicker)
    } else if generation.portal_wallpaper.is_some() {
        front == Some(ModalLayer::PortalWallpaper)
    } else if let Some(print) = generation.portal_print.as_ref() {
        // Print stands below every layer.
        front.is_none() && !print_is_isolated(state, print)
    } else {
        // A held answer's link card, drawn by the consent route.
        front == Some(ModalLayer::CameraConsent)
            && matches!(
                consent_views(state).first(),
                Some(ConsentView::ChooserLinks(_))
            )
    };
    uncovered.then_some(request)
}

fn file_question_window(generation: &GenerationState, window: &DesktopWindow) -> bool {
    generation
        .portal_file_chooser
        .as_ref()
        .and_then(|chooser| chooser.window)
        .is_some_and(|instance| is_question_window(window, instance))
}

/// Whether the file question's windows hold the keyboard: one of them is
/// focused and nothing in front takes keys before they reach a window.
fn file_question_holds_keyboard(state: &DesktopState, generation: &GenerationState) -> bool {
    state.focused_window.is_some_and(|focused| {
        state
            .windows
            .iter()
            .any(|window| window.id == focused && file_question_window(generation, window))
    }) && InteractionRoute::of(state).keyboard() == InteractionOwner::Shell
}

fn press_opened_dialog(press: Option<&LastPress>, chooser: &PortalFileChooser) -> bool {
    press.is_some_and(|press| {
        press.kind == PressKind::Trigger
            && press.application_id.as_deref() == Some(chooser.application_id.as_str())
            && press.application_instance == Some(chooser.application_instance)
            && keyboard_now()
                .checked_duration_since(press.at)
                .is_some_and(|since| since <= FILE_DIALOG_TRIGGER_WINDOW)
    })
}

/// The question on screen, which settles whenever it comes to be shown.
/// Every caller arms the same way: arming is decided here, from what is on
/// screen, not by the path that showed the question.
fn arriving_question(state: &DesktopState) -> Option<(u64, ArrivingKind)> {
    let generation = generation_state(state);
    if let Some(chooser) = generation.portal_file_chooser.as_ref() {
        return arriving_file_question(state, &generation, chooser)
            .map(|request| (request, ArrivingKind::File));
    }
    let Some(request) = shown_drawn_question(state, &generation) else {
        QUESTION_INPUT.with(|input| input.borrow_mut().armed = None);
        forget_question(SettlingPanel::PortalQuestion, |_| true);
        return None;
    };
    QUESTION_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        if input.armed.is_none_or(|armed| armed.request != request) {
            input.armed = Some(ArmedQuestion {
                request,
                in_run: false,
                file: None,
            });
            arm_question(&mut input, request);
        }
    });
    Some((request, ArrivingKind::Drawn))
}

fn arriving_file_question(
    state: &DesktopState,
    generation: &GenerationState,
    chooser: &PortalFileChooser,
) -> Option<u64> {
    let request = chooser.broker_request;
    // Before a launch claims the question nothing can answer it.
    let Some(instance) = chooser.window else {
        QUESTION_INPUT.with(|input| input.borrow_mut().armed = None);
        forget_question(SettlingPanel::PortalQuestion, |_| true);
        return None;
    };
    let windows = || {
        state
            .windows
            .iter()
            .filter(move |window| is_question_window(window, instance))
    };
    let shown = windows().any(|window| window.mapped && window.presentation.shown);
    let focused = state
        .focused_window
        .and_then(|focused| windows().find(|window| window.id == focused));
    let keyboard = focused.is_some() && file_question_holds_keyboard(state, generation);
    let focused = focused.map(|window| (window.id, window.mapped && window.presentation.shown));
    QUESTION_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        let fresh = input
            .armed
            .is_none_or(|armed| armed.request != request || armed.file.is_none());
        if fresh {
            input.armed = Some(ArmedQuestion {
                request,
                in_run: false,
                file: Some(FileQuestionLook::default()),
            });
            // Begin settled while no file dialog window is on screen yet.
            forget_question(SettlingPanel::PortalQuestion, |_| true);
            arrive_settled(SettlingPanel::PortalQuestion, (0, request));
        }
        let mut armed = input.armed.expect("armed above");
        let mut look = armed.file.expect("a file question's look");
        // Windows can receive focus before being mapped.
        let focused_appears = matches!(
            (look.focused, focused),
            (Some((before, false)), Some((now, true))) if before == now
        );
        let appears = (shown && !look.shown) || focused_appears;
        let entered = keyboard && !look.keyboard;
        let keyboard_arms = entered && !look.clicked_in;
        if entered {
            look.clicked_in = false;
        }
        let first_appearance = appears && !look.appeared;
        look.shown = shown;
        look.keyboard = keyboard;
        look.focused = focused;
        look.appeared |= appears;
        armed.file = Some(look);
        input.armed = Some(armed);
        if first_appearance && press_opened_dialog(input.last_press.as_ref(), chooser) {
            // The person opened this dialog: it takes input at once.
            forget_question(SettlingPanel::PortalQuestion, |_| true);
            arrive_settled(SettlingPanel::PortalQuestion, (0, request));
            if let Some(armed) = input.armed.as_mut() {
                armed.in_run = false;
            }
        } else if appears || keyboard_arms {
            arm_question(&mut input, request);
        }
    });
    Some(request)
}

/// Whether the file question's settle is running: its windows are shaded,
/// hold no pointer input of their own, and keys meant for them are dropped.
pub(super) fn file_question_settling(state: &DesktopState) -> bool {
    generation_state(state).portal_file_chooser.is_some()
        && portal_question_settle_wait(state).is_some()
}

thread_local! {
    /// The settle reading of the composition being drawn: the pointer hold,
    /// the shade, the enabled answers and the wake all decide from it.
    static COMPOSED_SETTLE: Cell<Option<Option<Duration>>> = const { Cell::new(None) };
}

pub(super) fn begin_composed_question_settle(state: &DesktopState) {
    COMPOSED_SETTLE.with(|composed| composed.set(None));
    let reading = portal_question_settle_wait(state);
    COMPOSED_SETTLE.with(|composed| composed.set(Some(reading)));
}

pub(super) fn end_composed_question_settle() {
    COMPOSED_SETTLE.with(|composed| composed.set(None));
}

/// How much longer the question on screen settles. Asked as every answer is
/// composed, so the answer that first shows it settled is known. Inside a
/// composition, the reading it took.
pub(super) fn portal_question_settle_wait(state: &DesktopState) -> Option<Duration> {
    if let Some(reading) = COMPOSED_SETTLE.with(Cell::get) {
        return reading;
    }
    settle_wait(
        SettlingPanel::PortalQuestion,
        arriving_question(state).map(|(request, _)| (0, request)),
    )
}
/// Whether a press arriving now is swallowed by the question on screen: it
/// is still settling, or the broker received the press before its enabled
/// answers were shown.
fn question_swallows_press(state: &DesktopState, kind: Option<ArrivingKind>) -> bool {
    let arriving = arriving_question(state);
    if let Some((request, _)) = arriving {
        QUESTION_INPUT.with(|input| {
            let mut input = input.borrow_mut();
            if input.request != request {
                input.request = request;
                input.blocked = input.held.clone();
            }
        });
    }
    let arriving = arriving.filter(|(_, arriving)| kind.is_none_or(|kind| kind == *arriving));
    press_swallowed(
        SettlingPanel::PortalQuestion,
        arriving.map(|(request, _)| (0, request)),
    )
}

/// The physical keys that are modifiers themselves: Ctrl, Shift, Alt, AltGr
/// and Super. Their presses neither open a dialog nor count as the last
/// press.
const PRESS_MODIFIER_EVDEV_CODES: [u32; 8] = [29, 97, 42, 54, 56, 100, 125, 126];

/// Whether `evdev_code` is one of F1-F24.
fn function_key(evdev_code: u32) -> bool {
    matches!(evdev_code, 59..=68 | 87 | 88 | 183..=194)
}

fn note_press(
    state: &DesktopState,
    kind: PressKind,
    window: Option<u64>,
    input: &mut QuestionInput,
) {
    let window = window.and_then(|id| state.windows.iter().find(|window| window.id == id));
    let kind = if window.is_some() {
        kind
    } else {
        PressKind::Other
    };
    input.last_press = Some(LastPress {
        at: keyboard_now(),
        kind,
        application_id: window.and_then(|window| window.application_id.clone()),
        application_instance: window.and_then(|window| window.application_instance),
    });
}

/// Remembers the person's physical pointer button press on `target_window`,
/// and whether it was made inside the file question's window after its
/// settle, which then moves the keyboard there without arming it again.
pub(super) fn note_physical_pointer_press(
    state: &DesktopState,
    button: u32,
    target_window: Option<u64>,
) {
    note_physical_window_press(state, button == PRIMARY_POINTER_BUTTON, target_window);
}

/// Records a physical touch/pen contact on `client_connection`'s `window` as a potential
/// file-dialog trigger (`focuses` indicates keyboard focus transfer).
/// Windows unknown under that client count as a contact nowhere in particular.
pub(super) fn note_physical_client_contact(
    state: &DesktopState,
    window: u64,
    client_connection: u64,
    focuses: bool,
) {
    let known = state
        .windows
        .iter()
        .any(|entry| entry.id == window && entry.client_connection == client_connection);
    if known {
        note_physical_window_press(state, focuses, Some(window));
    } else {
        QUESTION_INPUT
            .with(|input| note_press(state, PressKind::Other, None, &mut input.borrow_mut()));
    }
}

/// Records a physical window press as a potential file-dialog trigger and marks `clicked_in` when
/// `moves_keyboard` moves focus into a settled file dialog without re-arming.
fn note_physical_window_press(
    state: &DesktopState,
    moves_keyboard: bool,
    target_window: Option<u64>,
) {
    let generation = generation_state(state);
    let clicked_in = moves_keyboard
        && target_window.is_some_and(|target| {
            state
                .windows
                .iter()
                .any(|window| window.id == target && file_question_window(&generation, window))
        })
        && !file_question_holds_keyboard(state, &generation)
        && !file_question_settling(state);
    QUESTION_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        note_press(state, PressKind::Trigger, target_window, &mut input);
        if let Some(look) = input.armed.as_mut().and_then(|armed| armed.file.as_mut()) {
            look.clicked_in = clicked_in;
        }
    });
}

/// Remembers a physical touch or pen contact the desktop itself answers: it
/// lands on no window, so it opens no dialog. A contact no device made is
/// not the person's, and is never passed here.
pub(super) fn note_physical_contact(state: &DesktopState) {
    QUESTION_INPUT.with(|input| note_press(state, PressKind::Other, None, &mut input.borrow_mut()));
}

fn note_key_press(state: &DesktopState, key: &KeyPress, input: &mut QuestionInput) {
    let Some(physical) = key.physical_modifiers else {
        return;
    };
    if key.remote
        || key.state != ShortcutKeyState::Pressed
        || virtual_key_source().is_some()
        || PRESS_MODIFIER_EVDEV_CODES.contains(&key.evdev_code)
    {
        return;
    }
    input.last_key_press = Some(keyboard_now());
    let held = physical.ctrl || physical.alt || physical.logo;
    let alone = !(physical.ctrl || physical.alt || physical.logo || physical.shift);
    let kind = if held || (alone && function_key(key.evdev_code)) {
        PressKind::Trigger
    } else {
        PressKind::Other
    };
    note_press(state, kind, state.focused_window, input);
}

/// Whether a key is swallowed by the question on screen. A desktop-drawn
/// question swallows while it settles and is shown; a file question only
/// while its windows hold the keyboard, and every key while the focused one
/// of them is not yet on screen.
pub(super) fn question_shield_key(state: &DesktopState, key: &KeyPress) -> bool {
    if key.remote {
        return false;
    }
    let pressed = key.state == ShortcutKeyState::Pressed;
    let arriving = arriving_question(state);
    let generation = generation_state(state);
    let unseen_question_window = arriving.is_some_and(|(_, kind)| kind == ArrivingKind::File)
        && state.focused_window.is_some_and(|focused| {
            state.windows.iter().any(|window| {
                window.id == focused
                    && file_question_window(&generation, window)
                    && !(window.mapped && window.presentation.shown)
            })
        })
        && file_question_holds_keyboard(state, &generation);
    let applies = match arriving {
        Some((_, ArrivingKind::File)) => file_question_holds_keyboard(state, &generation),
        Some((_, ArrivingKind::Drawn)) => true,
        None => false,
    };
    drop(generation);
    let swallowing = pressed
        && applies
        && (unseen_question_window || question_swallows_press(state, arriving.map(|(_, k)| k)));
    let bypass = key.broker_owned || (key.modifiers.logo && key.evdev_code == LOCK_EVDEV_CODE);
    QUESTION_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        let blocked = input.blocked.contains(&key.evdev_code);
        if key.state == ShortcutKeyState::Released {
            input.held.remove(&key.evdev_code);
            input.blocked.remove(&key.evdev_code);
        } else {
            input.held.insert(key.evdev_code);
            if swallowing && !bypass {
                input.blocked.insert(key.evdev_code);
                // A typing run under way when the question armed keeps its
                // settle running until the person pauses.
                if input.armed.is_some_and(|armed| armed.in_run) {
                    restart_settle(SettlingPanel::PortalQuestion);
                }
            }
        }
        note_key_press(state, key, &mut input);
        !bypass && (blocked || (swallowing && pressed))
    })
}

/// Whether a pointer press is swallowed by a desktop-drawn question that
/// settles; its release is swallowed with it.
pub(super) fn question_shield_pointer(
    state: &mut DesktopState,
    button: u32,
    direction: DesktopPointerButtonState,
) -> bool {
    if direction != DesktopPointerButtonState::Pressed
        || !question_swallows_press(state, Some(ArrivingKind::Drawn))
    {
        return false;
    }
    update_generation_state(state, |generation| {
        if generation.portal_pointer_buttons.len() < 16 {
            generation.portal_pointer_buttons.insert(button);
        }
    });
    true
}

fn settling_question_window_at(state: &DesktopState, position: Point) -> Option<u64> {
    if !file_question_settling(state) {
        return None;
    }
    let generation = generation_state(state);
    state
        .windows
        .iter()
        .rev()
        .find(|window| {
            window.mapped && window.presentation.shown && window.rectangle.contains(position)
        })
        .filter(|window| file_question_window(&generation, window))
        .map(|window| window.id)
}

/// Holds a press off the file question's window while it settles: no focus
/// change, no raise. Its release is swallowed with it.
pub(super) fn question_window_press(
    state: &mut DesktopState,
    position: Point,
    button: u32,
    direction: DesktopPointerButtonState,
) -> bool {
    if direction != DesktopPointerButtonState::Pressed
        || settling_question_window_at(state, position).is_none()
    {
        return false;
    }
    QUESTION_INPUT.with(|input| {
        input.borrow_mut().window_buttons.insert(button);
    });
    update_generation_state(state, |generation| {
        if generation.portal_pointer_buttons.len() < 16 {
            generation.portal_pointer_buttons.insert(button);
        }
    });
    true
}

/// Whether the release of `button` ends a press held off the file question's
/// window, and so belongs to nothing.
pub(super) fn question_window_release(button: u32) -> bool {
    QUESTION_INPUT.with(|input| input.borrow_mut().window_buttons.remove(&button))
}

/// The file question's windows that stand shaded while it settles, as
/// rectangles: each mapped, shown one.
pub(super) fn settling_question_window_rectangles(state: &DesktopState) -> Vec<Rect> {
    if !file_question_settling(state) {
        return Vec::new();
    }
    let generation = generation_state(state);
    state
        .windows
        .iter()
        .filter(|window| {
            window.mapped && window.presentation.shown && file_question_window(&generation, window)
        })
        .map(|window| window.rectangle)
        .collect()
}

/// The settling file question's windows, unmapped ones included, which hold
/// no pointer input of their own meanwhile.
pub(super) fn settling_question_window_ids(state: &DesktopState) -> Vec<u64> {
    if !file_question_settling(state) {
        return Vec::new();
    }
    let generation = generation_state(state);
    state
        .windows
        .iter()
        .filter(|window| file_question_window(&generation, window))
        .map(|window| window.id)
        .collect()
}
