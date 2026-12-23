//! Pure account state, actions and completion identities. Secrets belong to the
//! short-lived native conversation, never to this model or its inspection.

use super::password;
use crate::service_locale::{deferred, DeferredText};
use seeddesk_app_media::picture::Picture;
use seeddesk_app_toolkit::user_profile::{self, Error, Snapshot};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedPicture {
    pub preview: Arc<Picture>,
    pub(crate) png: Arc<Vec<u8>>,
}
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum PictureDraft {
    #[default]
    Unchanged,
    Chosen(PreparedPicture),
    Reset,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordDialog {
    pub id: u64,
    pub view: password::View,
}
impl PasswordDialog {
    fn awaiting(&self, dialog: u64, prompt: u64) -> bool {
        self.id == dialog
            && self.view.outcome.is_none()
            && self.view.prompt.as_ref().map(|p| p.id) == Some(prompt)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Refresh,
    Name,
    Picture,
    PictureConversion,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkKind {
    Name,
    Picture,
    Password,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkStatus {
    Pending,
    NeedsInput,
    Succeeded,
    Failed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Work {
    pub id: u64,
    pub kind: WorkKind,
    pub status: WorkStatus,
}

pub enum Action {
    Refresh,
    EditName(String),
    ApplyName,
    DiscardName,
    ChoosePicture(PathBuf),
    ApplyPicture,
    ResetPicture,
    DiscardPicture,
    PasswordStart,
    PasswordRespond {
        dialog: u64,
        prompt: u64,
        secret: password::Secret,
    },
    PasswordCancel,
    ClearError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Refresh,
    SetName {
        name: String,
        revision: u64,
    },
    PreparePicture {
        path: PathBuf,
        revision: u64,
    },
    SetPicture {
        picture: PictureDraft,
        revision: u64,
    },
}
pub enum Effect {
    Service {
        id: u64,
        request: Request,
    },
    PasswordStart {
        dialog: u64,
    },
    PasswordRespond {
        dialog: u64,
        prompt: u64,
        secret: password::Secret,
    },
    PasswordCancel,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Profile(Snapshot),
    Picture(PreparedPicture),
}

const OTHER_ACCOUNT: &str =
    "The account service returned a different login identity. Reopen Account settings.";
pub const NAME_REFUSED: &str = "Use a full name without control characters, colons or commas.";
pub const PICTURE_UNREADABLE: &str =
    "This picture could not be opened. Choose a supported image with at most 64 million pixels.";
pub const PICTURE_UNCONVERTED: &str = "This picture could not be converted. Choose another image.";
pub const HOME_UNSENDABLE: &str = "Your home folder's path cannot be sent to the account service.";
pub const PICTURE_MISSING: &str = "Choose a picture first.";
const UNEXPECTED_REPLY: &str =
    "The account request returned an unexpected result. Refresh to try again.";

/// Every sentence SeedDesk itself gives an [`Error::Invalid`]: this page's own,
/// then the account client's. Anything else in one is shown as it came.
const OWN_REASONS: [&str; 10] = [
    NAME_REFUSED,
    PICTURE_UNREADABLE,
    PICTURE_UNCONVERTED,
    HOME_UNSENDABLE,
    PICTURE_MISSING,
    UNEXPECTED_REPLY,
    "The converted account picture could not be submitted.",
    "Your account picture could not be prepared in your home folder.",
    "Your account picture could not be prepared.",
    "The account service returned an invalid account. Refresh to try again.",
];

/// Why the account service did not do something, following the language.
fn service_failure(error: &Error) -> DeferredText {
    let key = match error {
        Error::Unavailable => "The account service is unavailable. Refresh to try again.",
        Error::Denied => "The host did not authorize this account change.",
        Error::Cancelled => "The account change was cancelled.",
        Error::Uncertain => {
            "The account service did not confirm the result. Refresh to check your account."
        }
        Error::Invalid(reason) => {
            return match OWN_REASONS.iter().find(|own| *own == reason) {
                Some(own) => deferred(own, &[]),
                None => reason.as_str().into(),
            }
        }
    };
    deferred(key, &[])
}

#[derive(Clone, Debug)]
pub struct State {
    uid: u32,
    login: Option<String>,
    pub profile: Option<Snapshot>,
    pub name_draft: String,
    pub picture_draft: PictureDraft,
    pub pending: Option<Pending>,
    pub error: Option<DeferredText>,
    pub password: Option<PasswordDialog>,
    pub password_outcome: Option<password::Outcome>,
    /// The latest submitted mutation, retained through refresh/conversion.
    /// It contains no credential or host prompt; inspection may project it.
    pub work: Option<Work>,
    name_revision: u64,
    picture_revision: u64,
    next_id: u64,
    in_flight: Option<(u64, Request, u64)>,
    initialized_name: bool,
    last_admitted_password_prompt: Option<(u64, u64)>,
}
impl State {
    pub fn new(uid: u32) -> Self {
        Self {
            uid,
            login: None,
            profile: None,
            name_draft: String::new(),
            picture_draft: PictureDraft::Unchanged,
            pending: None,
            error: None,
            password: None,
            password_outcome: None,
            work: None,
            name_revision: 0,
            picture_revision: 0,
            next_id: 1,
            in_flight: None,
            initialized_name: false,
            last_admitted_password_prompt: None,
        }
    }
    pub fn uid(&self) -> u32 {
        self.uid
    }
    /// Login identity is display-only; no action can change it.
    pub fn username(&self) -> Option<&str> {
        self.login.as_deref()
    }
    pub fn name_unsaved(&self) -> bool {
        self.initialized_name
            && self
                .profile
                .as_ref()
                .is_none_or(|s| self.name_draft != s.profile.real_name)
    }
    pub fn picture_unsaved(&self) -> bool {
        self.picture_draft != PictureDraft::Unchanged
    }
    pub fn unsaved(&self) -> bool {
        self.name_unsaved() || self.picture_unsaved()
    }
    fn mutation_busy(&self) -> bool {
        self.work
            .is_some_and(|w| matches!(w.status, WorkStatus::Pending | WorkStatus::NeedsInput))
    }
    /// Why the name as it is typed cannot be saved. It follows every edit, so it stands beside
    /// the box from the character that caused it until that character is gone. It is a key of
    /// the page's catalog.
    pub fn name_error(&self) -> Option<&'static str> {
        (self.name_unsaved() && !user_profile::valid_real_name(&self.name_draft))
            .then_some(NAME_REFUSED)
    }
    pub fn can_apply_name(&self) -> bool {
        !self.mutation_busy()
            && self.pending.is_none()
            && self.profile.is_some()
            && self.name_unsaved()
            && self.name_error().is_none()
    }
    pub fn can_apply_picture(&self) -> bool {
        !self.mutation_busy()
            && self.pending.is_none()
            && self.profile.is_some()
            && self.picture_unsaved()
    }
    fn id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
    fn service(&mut self, request: Request, pending: Pending) -> Vec<Effect> {
        if self.pending.is_some() {
            return Vec::new();
        }
        let id = self.id();
        self.pending = Some(pending);
        self.error = None;
        self.in_flight = Some((id, request.clone(), self.name_revision));
        let kind = match request {
            Request::SetName { .. } => Some(WorkKind::Name),
            Request::SetPicture { .. } => Some(WorkKind::Picture),
            _ => None,
        };
        if let Some(kind) = kind {
            self.work = Some(Work {
                id,
                kind,
                status: WorkStatus::Pending,
            });
        }
        vec![Effect::Service { id, request }]
    }
    pub fn act(&mut self, action: Action) -> Vec<Effect> {
        match action {
            Action::Refresh => self.service(Request::Refresh, Pending::Refresh),
            Action::EditName(name) => {
                self.name_revision += 1;
                self.initialized_name = true;
                self.name_draft = name;
                self.error = None;
                Vec::new()
            }
            Action::DiscardName => {
                self.name_revision += 1;
                self.name_draft = self
                    .profile
                    .as_ref()
                    .map(|s| s.profile.real_name.clone())
                    .unwrap_or_default();
                self.initialized_name = self.profile.is_some();
                Vec::new()
            }
            Action::ApplyName if self.can_apply_name() => self.service(
                Request::SetName {
                    name: self.name_draft.clone(),
                    revision: self.name_revision,
                },
                Pending::Name,
            ),
            Action::ApplyName => Vec::new(), // `name_error` says why beside the box.
            Action::ChoosePicture(path) => {
                if self.pending.is_some() {
                    return Vec::new();
                }
                self.picture_revision += 1;
                self.service(
                    Request::PreparePicture {
                        path,
                        revision: self.picture_revision,
                    },
                    Pending::PictureConversion,
                )
            }
            Action::ResetPicture => {
                self.picture_revision += 1;
                self.picture_draft = PictureDraft::Reset;
                self.error = None;
                Vec::new()
            }
            Action::DiscardPicture => {
                self.picture_revision += 1;
                self.picture_draft = PictureDraft::Unchanged;
                Vec::new()
            }
            Action::ApplyPicture if self.can_apply_picture() => self.service(
                Request::SetPicture {
                    picture: self.picture_draft.clone(),
                    revision: self.picture_revision,
                },
                Pending::Picture,
            ),
            Action::ApplyPicture => Vec::new(),
            Action::PasswordStart if self.password.is_none() && !self.mutation_busy() => {
                let id = self.id();
                self.last_admitted_password_prompt = None;
                self.password = Some(PasswordDialog {
                    id,
                    view: password::View::default(),
                });
                self.password_outcome = None;
                self.work = Some(Work {
                    id,
                    kind: WorkKind::Password,
                    status: WorkStatus::Pending,
                });
                vec![Effect::PasswordStart { dialog: id }]
            }
            Action::PasswordStart => Vec::new(),
            Action::PasswordRespond {
                dialog,
                prompt,
                secret,
            } => {
                if self
                    .password
                    .as_ref()
                    .is_some_and(|d| d.awaiting(dialog, prompt))
                {
                    vec![Effect::PasswordRespond {
                        dialog,
                        prompt,
                        secret,
                    }]
                } else {
                    Vec::new()
                } // discarded Secret is wiped by Drop.
            }
            Action::PasswordCancel => {
                if let Some(dialog) = self.password.take() {
                    if dialog.view.outcome.is_none() {
                        self.password_outcome =
                            Some(password::Outcome::Failed(password::Error::Cancelled));
                        self.work_finished(dialog.id, false);
                    }
                }
                vec![Effect::PasswordCancel]
            }
            Action::ClearError => {
                self.error = None;
                Vec::new()
            }
        }
    }
    fn matches_identity(&self, snapshot: &Snapshot) -> bool {
        snapshot.profile.uid == self.uid
            && self
                .login
                .as_deref()
                .is_none_or(|name| name == snapshot.profile.username)
    }
    pub fn observe(&mut self, result: Result<Snapshot, Error>) {
        match result {
            Ok(snapshot) => {
                if !self.matches_identity(&snapshot) {
                    self.error = Some(deferred(OTHER_ACCOUNT, &[]));
                    return;
                }
                let keep_name = self.name_unsaved();
                self.login = Some(snapshot.profile.username.clone());
                if !self.initialized_name || !keep_name {
                    self.name_draft = snapshot.profile.real_name.clone();
                    self.initialized_name = true;
                }
                self.profile = Some(snapshot);
            }
            Err(error) => {
                self.observation_failed(&error);
            }
        }
    }
    pub fn observation_failed(&mut self, error: &Error) {
        self.error = Some(service_failure(error));
    }
    pub fn complete(&mut self, id: u64, result: Result<Reply, Error>) {
        if self.in_flight.as_ref().map(|(pending, _, _)| *pending) != Some(id) {
            return;
        }
        let (_, request, started_name_revision) = self.in_flight.take().unwrap();
        self.pending = None;
        let result = match (&request, result) {
            (Request::PreparePicture { .. }, Ok(Reply::Profile(_)))
            | (
                Request::Refresh | Request::SetName { .. } | Request::SetPicture { .. },
                Ok(Reply::Picture(_)),
            ) => Err(Error::Invalid(UNEXPECTED_REPLY.into())),
            (_, result) => result,
        };
        self.work_finished(id, result.is_ok());
        match result {
            Ok(Reply::Profile(snapshot)) => {
                if !self.matches_identity(&snapshot) {
                    self.work_finished(id, false);
                    self.error = Some(deferred(OTHER_ACCOUNT, &[]));
                    return;
                }
                let replace_name = matches!(request, Request::SetName { revision, .. } if revision == self.name_revision);
                let clear_picture = matches!(request, Request::SetPicture { revision, .. } if revision == self.picture_revision);
                let later_name_draft =
                    (started_name_revision != self.name_revision).then(|| self.name_draft.clone());
                self.observe(Ok(snapshot));
                if let Some(draft) = later_name_draft {
                    self.name_draft = draft;
                } else if replace_name {
                    self.name_draft = self.profile.as_ref().unwrap().profile.real_name.clone();
                }
                if clear_picture {
                    self.picture_draft = PictureDraft::Unchanged;
                }
                self.error = None;
            }
            Ok(Reply::Picture(picture)) => {
                if matches!(request, Request::PreparePicture { revision, .. } if revision == self.picture_revision)
                {
                    self.picture_draft = PictureDraft::Chosen(picture);
                }
            }
            Err(error) => {
                self.error = Some(service_failure(&error));
            }
        }
    }
    pub fn password_update(&mut self, id: u64, mut view: password::View) {
        if let Some(dialog) = self.password.as_mut().filter(|d| d.id == id) {
            if dialog.view.outcome.is_some() {
                return;
            }
            if view.outcome.is_none()
                && view.prompt.as_ref().is_some_and(|prompt| {
                    self.last_admitted_password_prompt
                        .is_some_and(|(flow, answered)| flow == id && prompt.id <= answered)
                })
            {
                return; // queued before admission: never reopen an answered question.
            }
            if let Some(outcome) = &view.outcome {
                self.password_outcome = Some(outcome.clone());
                view.prompt = None;
            }
            if let Some(work) = self
                .work
                .as_mut()
                .filter(|w| w.id == id && w.kind == WorkKind::Password)
            {
                work.status = match &view.outcome {
                    Some(password::Outcome::Changed) => WorkStatus::Succeeded,
                    Some(password::Outcome::Failed(_)) => WorkStatus::Failed,
                    None if view.prompt.is_some() => WorkStatus::NeedsInput,
                    None => WorkStatus::Pending,
                };
            }
            dialog.view = view;
        }
    }
    /// Consume prompt only after synchronous enqueue succeeds; refusal keeps it retryable without
    /// retaining the response.
    pub fn password_response_enqueued(
        &mut self,
        dialog: u64,
        prompt: u64,
        result: Result<(), password::Error>,
    ) {
        let Some(current) = self
            .password
            .as_mut()
            .filter(|d| d.awaiting(dialog, prompt))
        else {
            return;
        };
        let status = match result {
            Ok(()) => {
                self.last_admitted_password_prompt = Some((dialog, prompt));
                current.view.prompt = None;
                WorkStatus::Pending
            }
            Err(error) => {
                self.error = Some(deferred(error.message(), &[]));
                WorkStatus::NeedsInput
            }
        };
        self.set_work_status(dialog, status);
    }
    fn set_work_status(&mut self, id: u64, status: WorkStatus) {
        if let Some(work) = self.work.as_mut().filter(|work| work.id == id) {
            work.status = status;
        }
    }
    fn work_finished(&mut self, id: u64, succeeded: bool) {
        self.set_work_status(
            id,
            if succeeded {
                WorkStatus::Succeeded
            } else {
                WorkStatus::Failed
            },
        );
    }
}
