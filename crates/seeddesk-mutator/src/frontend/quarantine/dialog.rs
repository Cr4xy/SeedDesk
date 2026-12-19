//! Runs PR/repo setup on a dedicated thread rather than the ordered disk worker so slow Git/GitHub
//! operations cannot block saves.

use super::*;
use crate::quarantine::{
    validate_quarantine_model, StartExternalAssetRepoReviewRequest, StartPrReviewRequest,
    StartedExternalAssetRepoReview, StartedPrReview, StartedQuarantineChat,
};
use seeddesk_asset_repositories::{
    configuration, status, status::CloneState, Locations, RepositoryName,
};
#[cfg(test)]
use std::collections::VecDeque;
use std::path::Path;

/// Pull-request review starter callback; production runs crate::quarantine::start_pr_review on
/// canonical_root, while tests inject a network-free runner.
pub(crate) type ReviewPrRunner =
    Arc<dyn Fn(&StartPrReviewRequest) -> anyhow::Result<StartedPrReview> + Send + Sync>;

pub(crate) fn production_review_pr_runner(canonical_root: PathBuf) -> ReviewPrRunner {
    Arc::new(move |request| crate::quarantine::start_pr_review(&canonical_root, request))
}

/// External asset repository review starter callback; production runs
/// crate::quarantine::start_external_asset_repo_review on the local clone, while tests inject their
/// own.
pub(crate) type ExternalRepoReviewRunner = Arc<
    dyn Fn(
            &Path,
            &Locations,
            &StartExternalAssetRepoReviewRequest,
        ) -> anyhow::Result<StartedExternalAssetRepoReview>
        + Send
        + Sync,
>;

pub(crate) fn production_external_repo_review_runner() -> ExternalRepoReviewRunner {
    Arc::new(|canonical_root, locations, request| {
        crate::quarantine::start_external_asset_repo_review(canonical_root, locations, request)
    })
}

/// How often a window with a review starting looks for its outcome. The
/// worker's answer waits in a channel; this is what keeps an otherwise idle
/// window turning until it is taken in.
const REVIEW_PR_POLL: Duration = Duration::from_millis(200);

/// What the dialog reviews: a GitHub pull request, or the newest commit of
/// an External asset repository the person configured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewPrMode {
    PullRequest,
    ExternalRepository,
}

/// The parts of the dialog the keyboard moves between, in reading order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewPrFocus {
    Mode,
    Reference,
    Repository,
    CodeModel,
    Lens,
    LensModel,
    Start,
    Cancel,
}

impl ReviewPrFocus {
    const ORDER: [Self; 8] = [
        Self::Mode,
        Self::Reference,
        Self::Repository,
        Self::CodeModel,
        Self::Lens,
        Self::LensModel,
        Self::Start,
        Self::Cancel,
    ];

    fn shown(self, mode: ReviewPrMode, lens: bool) -> bool {
        match self {
            Self::LensModel => lens,
            Self::Reference => mode == ReviewPrMode::PullRequest,
            Self::Repository => mode == ReviewPrMode::ExternalRepository,
            _ => true,
        }
    }

    pub(crate) fn moved(self, steps: isize, lens: bool, mode: ReviewPrMode) -> Self {
        let order: Vec<Self> = Self::ORDER
            .into_iter()
            .filter(|focus| focus.shown(mode, lens))
            .collect();
        let at = order.iter().position(|focus| *focus == self).unwrap_or(0) as isize;
        let count = order.len() as isize;
        order[usize::try_from((at + steps).rem_euclid(count)).unwrap_or(0)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewPrChooser {
    Code,
    Lens,
    Repository,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewPrControl {
    Mode(ReviewPrMode),
    Reference,
    Chooser(ReviewPrChooser),
    ListItem(usize),
    CloseList,
    Lens,
    Start,
    Cancel,
    /// The card's own text, which keeps the press.
    Card,
    /// The shade around the card, which keeps the press too: a form being
    /// filled in is never thrown away by a press beside it.
    Shade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReviewPrList {
    pub(crate) chooser: ReviewPrChooser,
    pub(crate) highlighted: usize,
}

pub(crate) struct ReviewPrDialog {
    pub(crate) mode: ReviewPrMode,
    pub(crate) reference: Editor,
    pub(super) history: EditHistory,
    pub(crate) focus: ReviewPrFocus,
    /// Every model a Quarantine review may run on that this window offers,
    /// in the catalog's order.
    pub(crate) models: Vec<AgentModel>,
    pub(crate) code_model: usize,
    pub(crate) lens: bool,
    pub(crate) lens_model: usize,
    pub(crate) repositories: ExternalRepositories,
    pub(crate) repository: usize,
    pub(crate) list: Option<ReviewPrList>,
    pub(crate) error: Option<super::super::notice::Notice>,
    /// A late clipboard reply belongs to this dialog, even after it closes.
    pub(super) paste_identity: String,
}

impl ReviewPrDialog {
    pub(crate) const PASTE_TARGET_PREFIX: &'static str = "review-pr:";

    pub(crate) fn paste_target(&self) -> String {
        format!("{}{}", Self::PASTE_TARGET_PREFIX, self.paste_identity)
    }

    pub(crate) fn chosen(&self, chooser: ReviewPrChooser) -> Option<AgentModel> {
        match chooser {
            ReviewPrChooser::Code => self.models.get(self.code_model).copied(),
            ReviewPrChooser::Lens => self.models.get(self.lens_model).copied(),
            ReviewPrChooser::Repository => None,
        }
    }

    pub(crate) fn chosen_repository(&self) -> Option<&ExternalRepositoryChoice> {
        self.repositories.choices().get(self.repository)
    }

    pub(crate) fn chosen_index(&self, chooser: ReviewPrChooser) -> usize {
        match chooser {
            ReviewPrChooser::Code => self.code_model,
            ReviewPrChooser::Lens => self.lens_model,
            ReviewPrChooser::Repository => self.repository,
        }
    }

    pub(crate) fn list_len(&self, chooser: ReviewPrChooser) -> usize {
        match chooser {
            ReviewPrChooser::Code | ReviewPrChooser::Lens => self.models.len(),
            ReviewPrChooser::Repository => self.repositories.choices().len(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ExternalRepositories {
    /// Not read yet: the dialog has not been switched to an external
    /// repository, or the configuration is being read off the window's thread.
    #[default]
    Reading,
    /// Read: the person's locations, when this session has any, and every
    /// External repository listed there, in the order they were added.
    Read {
        locations: Option<Locations>,
        choices: Vec<ExternalRepositoryChoice>,
    },
}

impl ExternalRepositories {
    pub(crate) fn choices(&self) -> &[ExternalRepositoryChoice] {
        match self {
            Self::Reading => &[],
            Self::Read { choices, .. } => choices,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExternalRepositoryStanding {
    Ready,
    Cloning,
    CloneFailed,
    NotCloned,
    /// Its history was rewritten under the approved commit; SeedDesk refuses
    /// to review it until the person resolved that.
    HistoryRewritten,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExternalRepositoryChoice {
    pub(crate) name: RepositoryName,
    pub(crate) candidate: Option<String>,
    pub(crate) approved: Option<String>,
    pub(crate) standing: ExternalRepositoryStanding,
}

impl ExternalRepositoryChoice {
    /// Its name as the dialog shows it, escaped like every value the card
    /// did not write itself.
    pub(crate) fn display_name(&self) -> String {
        crate::quarantine::sanitize_finding_text(self.name.as_str(), 128)
    }

    pub(crate) fn reviewable(&self) -> Option<&str> {
        match self.standing {
            ExternalRepositoryStanding::Ready => self.candidate.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn refusal(&self) -> Option<&'static str> {
        match self.standing {
            ExternalRepositoryStanding::Ready if self.candidate.is_some() => None,
            ExternalRepositoryStanding::Ready | ExternalRepositoryStanding::NotCloned => {
                Some("quarantine.dialog.external.not_cloned")
            }
            ExternalRepositoryStanding::Cloning => Some("quarantine.dialog.external.cloning"),
            ExternalRepositoryStanding::CloneFailed => {
                Some("quarantine.dialog.external.clone_failed")
            }
            ExternalRepositoryStanding::HistoryRewritten => {
                Some("quarantine.dialog.external.history_rewritten")
            }
        }
    }

    pub(crate) fn context(&self) -> String {
        use crate::ui::view::panels_localization::{format, text};
        if let Some(key) = self.refusal() {
            return text(key).to_owned();
        }
        let commit = short_review_commit(self.candidate.as_deref().unwrap_or_default());
        match self.approved.as_deref() {
            None => format("quarantine.dialog.external.initial", &[("commit", &commit)]),
            Some(approved) if Some(approved) == self.candidate.as_deref() => format(
                "quarantine.dialog.external.approved",
                &[("commit", &commit)],
            ),
            Some(approved) => format(
                "quarantine.dialog.external.update",
                &[
                    ("approved", &short_review_commit(approved)),
                    ("commit", &commit),
                ],
            ),
        }
    }
}

fn short_review_commit(commit: &str) -> String {
    crate::quarantine::sanitize_finding_text(&commit.chars().take(10).collect::<String>(), 10)
}

/// Lists configured External repositories with clone standing from the status file, omitting
/// co-developed ones. Unreadable config returns empty; unreadable status treats clones as unknown.
pub(crate) fn read_external_repositories(locations: &Locations) -> Vec<ExternalRepositoryChoice> {
    let configured = match configuration::read(locations) {
        Ok(configured) => configured,
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_review_pr_repositories_unreadable error={:?}\n",
                error.to_string()
            ));
            return Vec::new();
        }
    };
    let statuses = status::read(locations).unwrap_or_default();
    configured
        .repositories
        .into_iter()
        .filter(|entry| entry.trust.is_external())
        .map(|entry| {
            let recorded = statuses.repositories.get(&entry.name);
            let candidate = recorded
                .and_then(|status| status.upstream.as_deref().or(status.head.as_deref()))
                .map(|commit| commit.trim().to_ascii_lowercase())
                .filter(|commit| configuration::is_valid_commit(commit));
            let standing = match recorded {
                Some(status) if status.history_rewritten.is_some() => {
                    ExternalRepositoryStanding::HistoryRewritten
                }
                Some(_) if candidate.is_some() => ExternalRepositoryStanding::Ready,
                Some(status) if status.state == CloneState::Cloning => {
                    ExternalRepositoryStanding::Cloning
                }
                Some(status) if status.state == CloneState::CloneFailed => {
                    ExternalRepositoryStanding::CloneFailed
                }
                _ => ExternalRepositoryStanding::NotCloned,
            };
            ExternalRepositoryChoice {
                name: entry.name,
                candidate,
                approved: entry.approved_commit,
                standing,
            }
        })
        .collect()
}

/// The models a Quarantine review may run on, of those `enabled` offers:
/// Claude, Codex and Gemini, never a mixed chat.
pub(crate) fn quarantine_models(
    enabled: &std::collections::BTreeSet<Backend>,
    security: crate::SecurityOffer,
) -> Vec<AgentModel> {
    AgentModel::ALL
        .into_iter()
        .filter(|model| crate::model_offered(*model, enabled, security))
        .filter(|model| validate_quarantine_model(*model).is_ok())
        .collect()
}

/// Default security-lens model: picks the first model from another provider than code so both
/// lenses do not share one family's blind spots. Falls back to another model of the same provider,
/// or the same model if only one exists.
pub(crate) fn default_lens_model(models: &[AgentModel], code: usize) -> usize {
    let Some(code_model) = models.get(code) else {
        return 0;
    };
    models
        .iter()
        .position(|model| model.backend() != code_model.backend())
        .or_else(|| {
            models
                .iter()
                .enumerate()
                .position(|(index, _)| index != code)
        })
        .unwrap_or(code)
}

pub(crate) enum StartedReview {
    PullRequest(StartedPrReview),
    ExternalRepository(StartedExternalAssetRepoReview),
}

pub(crate) struct ReviewPrOutcome {
    attempt: u64,
    result: Result<StartedReview, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExternalRepoReviewJob {
    pub(crate) canonical_root: PathBuf,
    pub(crate) locations: Locations,
    pub(crate) request: StartExternalAssetRepoReviewRequest,
}

pub(crate) struct ReviewPrWorker {
    runner: ReviewPrRunner,
    external_runner: ExternalRepoReviewRunner,
    sender: mpsc::Sender<ReviewPrOutcome>,
    receiver: mpsc::Receiver<ReviewPrOutcome>,
    next_attempt: u64,
    pub(crate) running: Option<(u64, StartPrReviewRequest)>,
    pub(crate) running_external: Option<(u64, ExternalRepoReviewJob)>,
    next_poll: Option<Instant>,
    /// A test's hold on the worker: starts wait here, in order, until the
    /// test runs them on its own thread ([`Mutator::run_held_review_pr`]).
    #[cfg(test)]
    pub(crate) held: Option<VecDeque<(u64, StartPrReviewRequest)>>,
    #[cfg(test)]
    pub(crate) held_external: Option<VecDeque<(u64, ExternalRepoReviewJob)>>,
}

impl ReviewPrWorker {
    pub(crate) fn new(runner: ReviewPrRunner) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            runner,
            external_runner: production_external_repo_review_runner(),
            sender,
            receiver,
            next_attempt: 1,
            running: None,
            running_external: None,
            next_poll: None,
            #[cfg(test)]
            held: None,
            #[cfg(test)]
            held_external: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_runner(&mut self, runner: ReviewPrRunner) {
        self.runner = runner;
    }

    #[cfg(test)]
    pub(crate) fn set_external_runner(&mut self, runner: ExternalRepoReviewRunner) {
        self.external_runner = runner;
    }

    pub(crate) fn busy(&self) -> bool {
        self.running.is_some() || self.running_external.is_some()
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.next_poll.filter(|_| self.busy())
    }

    fn next_attempt(&mut self) -> u64 {
        let attempt = self.next_attempt;
        self.next_attempt += 1;
        attempt
    }

    fn spawn(
        &mut self,
        attempt: u64,
        job: impl FnOnce() -> anyhow::Result<StartedReview> + Send + 'static,
    ) -> anyhow::Result<()> {
        let sender = self.sender.clone();
        thread::Builder::new()
            .name("mutator-review-pr".to_owned())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                    .unwrap_or_else(|_| {
                        Err(anyhow::anyhow!(
                            "Starting the review stopped unexpectedly; nothing more is known."
                        ))
                    })
                    .map_err(|error| format!("{error:#}"));
                let _ = sender.send(ReviewPrOutcome { attempt, result });
            })?;
        self.next_poll = Some(seeddesk_core::clock::behaviour() + REVIEW_PR_POLL);
        Ok(())
    }

    fn dispatch(&mut self, request: StartPrReviewRequest) -> anyhow::Result<u64> {
        let attempt = self.next_attempt();
        #[cfg(test)]
        if let Some(held) = self.held.as_mut() {
            held.push_back((attempt, request.clone()));
            self.running = Some((attempt, request));
            return Ok(attempt);
        }
        let runner = Arc::clone(&self.runner);
        let carried = request.clone();
        self.spawn(attempt, move || {
            runner(&carried).map(StartedReview::PullRequest)
        })?;
        self.running = Some((attempt, request));
        Ok(attempt)
    }

    fn dispatch_external(&mut self, job: ExternalRepoReviewJob) -> anyhow::Result<u64> {
        let attempt = self.next_attempt();
        #[cfg(test)]
        if let Some(held) = self.held_external.as_mut() {
            held.push_back((attempt, job.clone()));
            self.running_external = Some((attempt, job));
            return Ok(attempt);
        }
        let runner = Arc::clone(&self.external_runner);
        let carried = job.clone();
        self.spawn(attempt, move || {
            runner(
                &carried.canonical_root,
                &carried.locations,
                &carried.request,
            )
            .map(StartedReview::ExternalRepository)
        })?;
        self.running_external = Some((attempt, job));
        Ok(attempt)
    }
}

/// The review chats this window still owes an opening, and the one it opens.
#[derive(Default)]
pub(crate) struct QuarantineStarts {
    pub(crate) owed: BTreeSet<String>,
    retry_at: BTreeMap<String, Instant>,
}

impl QuarantineStarts {
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let now = seeddesk_core::clock::behaviour();
        self.retry_at.values().copied().filter(|at| *at > now).min()
    }
}

/// How long a review chat's opening that could not go yet waits before it is
/// tried again.
const QUARANTINE_START_RETRY: Duration = Duration::from_millis(250);

impl Mutator {
    pub(crate) fn open_review_pr_dialog(&mut self) {
        if self.review_pr.is_some() {
            return;
        }
        self.close_picker();
        self.close_chat_menu();
        self.close_chat_settings_menu();
        let models = quarantine_models(&self.settings.enabled_providers, self.security_offer);
        let lens_model = default_lens_model(&models, 0);
        self.review_pr = Some(ReviewPrDialog {
            mode: ReviewPrMode::PullRequest,
            reference: Editor::default(),
            history: EditHistory::default(),
            focus: ReviewPrFocus::Reference,
            lens: !models.is_empty(),
            models,
            code_model: 0,
            lens_model,
            repositories: ExternalRepositories::Reading,
            repository: 0,
            list: None,
            error: None,
            paste_identity: uuid::Uuid::new_v4().simple().to_string(),
        });
        let _ = diagnostic_line("mutator_review_pr_dialog_opened\n".to_owned());
        self.restart_caret();
        self.frames.invalidate();
    }

    /// Put the dialog away. A review already starting goes on: its chats
    /// open when it is done, which is what Start asked for.
    pub(crate) fn close_review_pr_dialog(&mut self) {
        if self.review_pr.take().is_some() {
            self.frames.invalidate();
        }
    }

    pub(crate) fn review_pr_running(&self) -> bool {
        self.review_pr_worker.busy()
    }

    /// Switch the dialog between a pull request and an External repository.
    /// Switching to a repository reads the configured ones afresh, off the
    /// window's thread; nothing typed or chosen is lost either way.
    pub(crate) fn set_review_pr_mode(&mut self, mode: ReviewPrMode) {
        let running = self.review_pr_running();
        let Some(dialog) = self.review_pr.as_mut() else {
            return;
        };
        dialog.list = None;
        dialog.focus = ReviewPrFocus::Mode;
        if running || dialog.mode == mode {
            self.frames.invalidate();
            return;
        }
        dialog.mode = mode;
        dialog.error = None;
        let _ = diagnostic_line(format!(
            "mutator_review_pr_mode mode={}\n",
            match mode {
                ReviewPrMode::PullRequest => "pull_request",
                ReviewPrMode::ExternalRepository => "external_repository",
            }
        ));
        if mode == ReviewPrMode::ExternalRepository {
            self.read_review_pr_repositories();
        }
        self.restart_caret();
        self.frames.invalidate();
    }

    /// Read the configured External repositories and their clones' standing
    /// off the window's thread, and offer them in the dialog that asked. A
    /// reply after that dialog closed offers nothing.
    fn read_review_pr_repositories(&mut self) {
        let Some(dialog) = self.review_pr.as_mut() else {
            return;
        };
        let identity = dialog.paste_identity.clone();
        if !matches!(dialog.repositories, ExternalRepositories::Read { .. }) {
            dialog.repositories = ExternalRepositories::Reading;
        }
        let queued = self.filesystem(
            format!("review-pr-repositories:{identity}"),
            crate::frontend::filesystem::ProgressLabel::silent(),
            || {
                let locations = crate::workspace::asset_repository_locations();
                let choices = locations
                    .as_ref()
                    .map(read_external_repositories)
                    .unwrap_or_default();
                (locations, choices)
            },
            move |window, (locations, choices)| {
                let Some(dialog) = window
                    .review_pr
                    .as_mut()
                    .filter(|dialog| dialog.paste_identity == identity)
                else {
                    return;
                };
                let _ = diagnostic_line(format!(
                    "mutator_review_pr_repositories external={} ready={}\n",
                    choices.len(),
                    choices
                        .iter()
                        .filter(|choice| choice.reviewable().is_some())
                        .count()
                ));
                // Keep the person's choice where it is still listed;
                // otherwise start on the first repository a review can read.
                let kept = dialog
                    .chosen_repository()
                    .map(|choice| choice.name.clone())
                    .and_then(|name| choices.iter().position(|choice| choice.name == name));
                dialog.repository = kept
                    .or_else(|| {
                        choices
                            .iter()
                            .position(|choice| choice.reviewable().is_some())
                    })
                    .unwrap_or(0);
                dialog.repositories = ExternalRepositories::Read { locations, choices };
                if dialog
                    .list
                    .is_some_and(|list| list.chooser == ReviewPrChooser::Repository)
                {
                    dialog.list = None;
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    pub(crate) fn press_review_pr(&mut self, control: ReviewPrControl) {
        let running = self.review_pr_running();
        let Some(dialog) = self.review_pr.as_mut() else {
            return;
        };
        match control {
            ReviewPrControl::Mode(mode) => {
                self.set_review_pr_mode(mode);
                return;
            }
            ReviewPrControl::Reference => {
                dialog.list = None;
                if dialog.mode != ReviewPrMode::PullRequest {
                    return;
                }
                dialog.focus = ReviewPrFocus::Reference;
                self.restart_caret();
            }
            ReviewPrControl::Chooser(chooser) => {
                if running
                    || (chooser == ReviewPrChooser::Lens && !dialog.lens)
                    || (chooser == ReviewPrChooser::Repository
                        && dialog.mode != ReviewPrMode::ExternalRepository)
                {
                    return;
                }
                dialog.focus = match chooser {
                    ReviewPrChooser::Code => ReviewPrFocus::CodeModel,
                    ReviewPrChooser::Lens => ReviewPrFocus::LensModel,
                    ReviewPrChooser::Repository => ReviewPrFocus::Repository,
                };
                dialog.list = match dialog.list {
                    Some(list) if list.chooser == chooser => None,
                    _ if dialog.list_len(chooser) == 0 => None,
                    _ => Some(ReviewPrList {
                        chooser,
                        highlighted: dialog.chosen_index(chooser),
                    }),
                };
            }
            ReviewPrControl::ListItem(index) => {
                if let Some(list) = dialog.list.take() {
                    if index < dialog.list_len(list.chooser) {
                        choose_from_list(dialog, list.chooser, index);
                    }
                }
            }
            ReviewPrControl::CloseList => dialog.list = None,
            ReviewPrControl::Lens => {
                dialog.list = None;
                dialog.focus = ReviewPrFocus::Lens;
                if !running && !dialog.models.is_empty() {
                    dialog.lens = !dialog.lens;
                }
            }
            ReviewPrControl::Start => {
                dialog.list = None;
                self.start_review();
            }
            ReviewPrControl::Cancel => self.close_review_pr_dialog(),
            ReviewPrControl::Card | ReviewPrControl::Shade => dialog.list = None,
        }
        self.frames.invalidate();
    }

    pub(crate) fn handle_review_pr_key(&mut self, event: KeyEvent) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        let backwards = self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab;
        let running = self.review_pr_running();
        let Some(dialog) = self.review_pr.as_mut() else {
            return;
        };
        let focus = dialog.focus;
        if let Some(mut list) = dialog.list {
            let count = dialog.list_len(list.chooser).max(1);
            match event.keysym {
                Keysym::Up => list.highlighted = (list.highlighted + count - 1) % count,
                Keysym::Down => list.highlighted = (list.highlighted + 1) % count,
                Keysym::Home => list.highlighted = 0,
                Keysym::End => list.highlighted = count - 1,
                Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                    dialog.list = None;
                    if list.highlighted < dialog.list_len(list.chooser) {
                        choose_from_list(dialog, list.chooser, list.highlighted);
                    }
                    self.frames.invalidate();
                    return;
                }
                Keysym::Escape | Keysym::Tab | Keysym::ISO_Left_Tab => {
                    dialog.list = None;
                    self.frames.invalidate();
                    return;
                }
                _ => return,
            }
            dialog.list = Some(list);
            self.frames.invalidate();
            return;
        }
        match event.keysym {
            Keysym::Escape => {
                self.close_review_pr_dialog();
                return;
            }
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                dialog.history.run = None;
                dialog.focus =
                    focus.moved(if backwards { -1 } else { 1 }, dialog.lens, dialog.mode);
                self.restart_caret();
            }
            Keysym::Return | Keysym::KP_Enter if focus == ReviewPrFocus::Cancel => {
                self.close_review_pr_dialog();
                return;
            }
            Keysym::Return | Keysym::KP_Enter => self.start_review(),
            Keysym::space | Keysym::Left | Keysym::Right | Keysym::Up | Keysym::Down
                if focus == ReviewPrFocus::Mode =>
            {
                let mode = match (event.keysym, dialog.mode) {
                    (Keysym::Left | Keysym::Up, _) => ReviewPrMode::PullRequest,
                    (Keysym::Right | Keysym::Down, _) => ReviewPrMode::ExternalRepository,
                    (_, ReviewPrMode::PullRequest) => ReviewPrMode::ExternalRepository,
                    (_, ReviewPrMode::ExternalRepository) => ReviewPrMode::PullRequest,
                };
                self.set_review_pr_mode(mode);
                return;
            }
            Keysym::space if focus == ReviewPrFocus::Lens => {
                if !running && !dialog.models.is_empty() {
                    dialog.lens = !dialog.lens;
                }
            }
            Keysym::space if focus == ReviewPrFocus::Start => self.start_review(),
            Keysym::space if focus == ReviewPrFocus::Cancel => {
                self.close_review_pr_dialog();
                return;
            }
            Keysym::space | Keysym::Down | Keysym::Up
                if matches!(
                    focus,
                    ReviewPrFocus::CodeModel | ReviewPrFocus::LensModel | ReviewPrFocus::Repository
                ) && !running =>
            {
                let chooser = match focus {
                    ReviewPrFocus::CodeModel => ReviewPrChooser::Code,
                    ReviewPrFocus::LensModel => ReviewPrChooser::Lens,
                    _ => ReviewPrChooser::Repository,
                };
                let count = dialog.list_len(chooser);
                if count == 0 {
                    // Nothing to choose: the list neither drops nor steps.
                } else if event.keysym == Keysym::space {
                    dialog.list = Some(ReviewPrList {
                        chooser,
                        highlighted: dialog.chosen_index(chooser),
                    });
                } else {
                    let current = dialog.chosen_index(chooser);
                    let next = if event.keysym == Keysym::Down {
                        (current + 1) % count
                    } else {
                        (current + count - 1) % count
                    };
                    choose_from_list(dialog, chooser, next);
                }
            }
            _ if focus != ReviewPrFocus::Reference => {}
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if edit.changes_text() {
                    self.edit_review_pr_reference(|editor, history| {
                        history.try_apply(editor, edit)
                    });
                } else {
                    dialog.history.run = None;
                    dialog.reference.apply(edit);
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_review_pr_selection(false),
            _ if command == Some(TextFieldCommand::Cut) => self.copy_review_pr_selection(true),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_review_pr_reference(),
            _ if command == Some(TextFieldCommand::Undo) => {
                self.edit_review_pr_reference(|editor, history| history.try_undo(editor));
            }
            _ if command == Some(TextFieldCommand::Redo) => {
                self.edit_review_pr_reference(|editor, history| history.try_redo(editor));
            }
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                if let Some(text) = event.utf8 {
                    self.insert_review_pr_text(&text, true);
                }
            }
            _ => {}
        }
        self.frames.invalidate();
    }

    fn edit_review_pr_reference(
        &mut self,
        operation: impl FnOnce(&mut Editor, &mut EditHistory) -> Result<bool>,
    ) {
        let Some(dialog) = self.review_pr.as_mut() else {
            return;
        };
        match operation(&mut dialog.reference, &mut dialog.history) {
            Ok(true) => {
                dialog.error = None;
                self.restart_caret();
            }
            Ok(false) => {}
            Err(error) => {
                dialog.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                    "dialog.error.edit_field",
                    &[("error", &format!("{error:#}"))],
                    None,
                    "dialog.error.edit_field.overflow",
                ));
            }
        }
        self.frames.invalidate();
    }

    /// Type or paste `text` into the pull request field. A reference is one
    /// line, so line breaks and other control characters become spaces.
    pub(crate) fn insert_review_pr_text(&mut self, text: &str, typing: bool) {
        let cleaned = collapse_control_runs(text, false);
        if cleaned.is_empty() {
            return;
        }
        let Some(dialog) = self.review_pr.as_ref() else {
            return;
        };
        if editor_bytes_after_replacement(&dialog.reference, cleaned.len())
            > MAX_REVIEW_PR_REFERENCE_BYTES
        {
            if let Some(dialog) = self.review_pr.as_mut() {
                dialog.error = Some(crate::ui::view::panels_localization::notice(
                    "quarantine.dialog.error.too_long",
                    &[],
                    None,
                ));
            }
            self.frames.invalidate();
            return;
        }
        self.edit_review_pr_reference(|editor, history| {
            let mut characters = cleaned.chars();
            let first = characters.next().expect("nonempty insertion");
            if typing && characters.next().is_none() {
                history.try_insert(editor, first)
            } else {
                history.try_paste(editor, &cleaned)
            }
        });
    }

    fn copy_review_pr_selection(&mut self, cut: bool) {
        let Some(text) = self
            .review_pr
            .as_ref()
            .and_then(|dialog| dialog.reference.selected_text())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        if !self.set_clipboard(text) {
            return;
        }
        if cut {
            self.edit_review_pr_reference(|editor, history| history.try_take_selection(editor));
        }
    }

    pub(crate) fn paste_review_pr_reference(&mut self) {
        if let Some(text) = self.owned_clipboard_text() {
            self.insert_review_pr_text(&text, false);
            return;
        }
        let Some(target) = self.review_pr.as_ref().map(ReviewPrDialog::paste_target) else {
            return;
        };
        if let Err(PanelPasteRefusal::Reported(message)) =
            self.request_panel_clipboard_text("mutator-review-pr-clipboard-reader", "pr", &target)
        {
            if let Some(dialog) = self.review_pr.as_mut() {
                dialog.error = Some(message);
            }
            self.frames.invalidate();
        }
    }

    /// Take in a clipboard reply addressed to the dialog's field, if the
    /// dialog it was asked for still stands.
    pub(crate) fn apply_review_pr_paste(
        &mut self,
        target: &str,
        content: io::Result<PastedContent>,
    ) {
        if self
            .review_pr
            .as_ref()
            .is_none_or(|dialog| dialog.paste_target() != target)
        {
            return;
        }
        match content {
            Ok(PastedContent::Text(text)) => self.insert_review_pr_text(&text, false),
            other => {
                if let Some(dialog) = self.review_pr.as_mut() {
                    dialog.error = Some(match other {
                        Err(error) => crate::ui::view::panels_localization::notice_with_heading(
                            "dialog.error.read_clipboard",
                            &[("error", &error.to_string())],
                            None,
                            "dialog.error.read_clipboard.overflow",
                        ),
                        _ => crate::ui::view::panels_localization::notice(
                            "dialog.error.picture_field",
                            &[],
                            None,
                        ),
                    });
                }
                self.frames.invalidate();
            }
        }
    }

    pub(crate) fn start_review(&mut self) {
        match self.review_pr.as_ref().map(|dialog| dialog.mode) {
            Some(ReviewPrMode::PullRequest) => self.start_review_pr(),
            Some(ReviewPrMode::ExternalRepository) => self.start_external_repo_review(),
            None => {}
        }
    }

    /// Start a review of the chosen External repository's fetched commit off
    /// the window's thread. The commit named is the one the dialog showed, so
    /// a fetch landing meanwhile never changes what is reviewed.
    pub(crate) fn start_external_repo_review(&mut self) {
        if self.review_pr_running() {
            return;
        }
        let canonical_root = self.project_root.clone();
        let Some(dialog) = self.review_pr.as_mut() else {
            return;
        };
        let refusal = match &dialog.repositories {
            ExternalRepositories::Reading => Some("quarantine.dialog.external.reading"),
            ExternalRepositories::Read {
                locations: None, ..
            } => Some("quarantine.dialog.external.none"),
            ExternalRepositories::Read { choices, .. } if choices.is_empty() => {
                Some("quarantine.dialog.external.none")
            }
            ExternalRepositories::Read { .. } => match dialog.chosen_repository() {
                None => Some("quarantine.dialog.external.none"),
                Some(choice) => choice.refusal(),
            },
        }
        .or_else(|| {
            dialog
                .models
                .is_empty()
                .then_some("quarantine.dialog.error.no_models")
        });
        if let Some(key) = refusal {
            dialog.error = Some(crate::ui::view::panels_localization::notice(key, &[], None));
            self.frames.invalidate();
            return;
        }
        let (
            Some(code_review_model),
            Some(choice),
            ExternalRepositories::Read {
                locations: Some(locations),
                ..
            },
        ) = (
            dialog.chosen(ReviewPrChooser::Code),
            dialog.chosen_repository(),
            &dialog.repositories,
        )
        else {
            return;
        };
        let request = StartExternalAssetRepoReviewRequest {
            repository: choice.name.clone(),
            candidate_commit: choice.reviewable().map(str::to_owned),
            code_review_model,
            security_lens_model: dialog
                .lens
                .then(|| dialog.chosen(ReviewPrChooser::Lens))
                .flatten(),
        };
        let update = choice.approved.is_some();
        let job = ExternalRepoReviewJob {
            canonical_root,
            locations: locations.clone(),
            request,
        };
        dialog.error = None;
        dialog.list = None;
        let _ = diagnostic_line(format!(
            "mutator_external_repo_review_started code_model={} lens_model={} update={}\n",
            job.request.code_review_model.spec().key,
            job.request
                .security_lens_model
                .map_or("none", |model| model.spec().key),
            update
        ));
        if let Err(error) = self.review_pr_worker.dispatch_external(job) {
            if let Some(dialog) = self.review_pr.as_mut() {
                dialog.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                    "quarantine.dialog.error.worker",
                    &[("error", &format!("{error:#}"))],
                    None,
                    "external.message_details",
                ));
            }
        }
        self.frames.invalidate();
    }

    /// Start the review the dialog describes, off the window's thread. The
    /// dialog keeps everything typed into it, and stands while the review is
    /// prepared.
    pub(crate) fn start_review_pr(&mut self) {
        if self.review_pr_running() {
            return;
        }
        let Some(dialog) = self.review_pr.as_mut() else {
            return;
        };
        let reference = dialog.reference.text().trim().to_owned();
        let refusal = if reference.is_empty() {
            Some("quarantine.dialog.error.empty")
        } else if dialog.models.is_empty() {
            Some("quarantine.dialog.error.no_models")
        } else {
            None
        };
        if let Some(key) = refusal {
            dialog.error = Some(crate::ui::view::panels_localization::notice(key, &[], None));
            dialog.focus = if reference.is_empty() {
                ReviewPrFocus::Reference
            } else {
                dialog.focus
            };
            self.frames.invalidate();
            return;
        }
        let Some(code_review_model) = dialog.chosen(ReviewPrChooser::Code) else {
            return;
        };
        let request = StartPrReviewRequest {
            pr_input: reference,
            code_review_model,
            security_lens_model: dialog
                .lens
                .then(|| dialog.chosen(ReviewPrChooser::Lens))
                .flatten(),
        };
        dialog.error = None;
        dialog.list = None;
        let _ = diagnostic_line(format!(
            "mutator_review_pr_started code_model={} lens_model={}\n",
            request.code_review_model.spec().key,
            request
                .security_lens_model
                .map_or("none", |model| model.spec().key),
        ));
        if let Err(error) = self.review_pr_worker.dispatch(request) {
            if let Some(dialog) = self.review_pr.as_mut() {
                dialog.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                    "quarantine.dialog.error.worker",
                    &[("error", &format!("{error:#}"))],
                    None,
                    "external.message_details",
                ));
            }
        }
        self.frames.invalidate();
    }

    /// Run a test's held start on the test's own thread and hand its outcome
    /// to the window's channel, where [`Mutator::poll_review_pr`] finds it.
    #[cfg(test)]
    pub(crate) fn run_held_review_pr(&mut self) -> bool {
        let worker = &mut self.review_pr_worker;
        let (attempt, result) =
            if let Some((attempt, request)) = worker.held.as_mut().and_then(VecDeque::pop_front) {
                (
                    attempt,
                    (worker.runner)(&request).map(StartedReview::PullRequest),
                )
            } else if let Some((attempt, job)) =
                worker.held_external.as_mut().and_then(VecDeque::pop_front)
            {
                (
                    attempt,
                    (worker.external_runner)(&job.canonical_root, &job.locations, &job.request)
                        .map(StartedReview::ExternalRepository),
                )
            } else {
                return false;
            };
        let result = result.map_err(|error| format!("{error:#}"));
        let _ = worker.sender.send(ReviewPrOutcome { attempt, result });
        true
    }

    /// Take in a finished start: list and open its chats and owe each its
    /// opening, or say in the dialog why nothing was created.
    pub(crate) fn poll_review_pr(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if self.review_pr_worker.busy() {
            self.review_pr_worker.next_poll = Some(now + REVIEW_PR_POLL);
        }
        while let Ok(outcome) = self.review_pr_worker.receiver.try_recv() {
            self.apply_review_pr_outcome(outcome);
        }
        self.follow_quarantine_starts();
    }

    #[cfg(test)]
    pub(crate) fn await_review_pr(&mut self) {
        let outcome = self
            .review_pr_worker
            .receiver
            .recv_timeout(Duration::from_secs(600))
            .expect("the review worker answered");
        self.apply_review_pr_outcome(outcome);
    }

    fn apply_review_pr_outcome(&mut self, outcome: ReviewPrOutcome) {
        {
            let worker = &mut self.review_pr_worker;
            if worker
                .running
                .as_ref()
                .is_some_and(|(attempt, _)| *attempt == outcome.attempt)
            {
                worker.running = None;
            } else if worker
                .running_external
                .as_ref()
                .is_some_and(|(attempt, _)| *attempt == outcome.attempt)
            {
                worker.running_external = None;
            } else {
                return;
            }
            worker.next_poll = None;
            match outcome.result {
                Ok(StartedReview::PullRequest(started)) => self.adopt_started_review(started),
                Ok(StartedReview::ExternalRepository(started)) => {
                    self.adopt_started_external_review(started)
                }
                Err(error) => {
                    // Error text may quote untrusted PR/repository paths or Git/GitHub messages, so
                    // escape the whole string as external text.
                    let _ = diagnostic_line(format!(
                        "mutator_review_pr_failed reason={}\n",
                        crate::external_repository_text(&error)
                    ));
                    let notice = crate::ui::view::panels_localization::notice_with_heading(
                        "quarantine.dialog.error.failed",
                        &[],
                        Some(error),
                        "quarantine.dialog.error.failed",
                    );
                    match self.review_pr.as_mut() {
                        Some(dialog) => dialog.error = Some(notice),
                        None => self.notice = Some(notice),
                    }
                }
            }
            self.frames.invalidate();
        }
    }

    /// Put the review's chats in the sidebar, open its first lens and owe
    /// every lens its opening.
    fn adopt_started_review(&mut self, started: StartedPrReview) {
        let _ = diagnostic_line(format!(
            "mutator_review_pr_created bundle={} chats={}\n",
            started.bundle_id,
            started.chats.len()
        ));
        self.adopt_review_chats(&started.chats);
    }

    fn adopt_started_external_review(&mut self, started: StartedExternalAssetRepoReview) {
        let _ = diagnostic_line(format!(
            "mutator_external_repo_review_created bundle={} chats={} update={}\n",
            started.bundle_id,
            started.chats.len(),
            started.base_commit.is_some()
        ));
        self.adopt_review_chats(&started.chats);
    }

    fn adopt_review_chats(&mut self, chats: &[StartedQuarantineChat]) {
        let started = chats;
        for chat in started {
            self.await_chat(chat.identity.clone());
            self.quarantine_starts.owed.insert(chat.identity.clone());
        }
        if let Some(primary) = started.first() {
            self.request_selection_of_preparing_chat(primary.identity.clone());
        }
        self.close_review_pr_dialog();
        self.readiness.models = true;
    }

    /// Send each review chat's opening once its row is listed, as a person's
    /// Enter on a prepared opening sends it.
    pub(crate) fn follow_quarantine_starts(&mut self) {
        if self.quarantine_starts.owed.is_empty() {
            return;
        }
        let now = seeddesk_core::clock::behaviour();
        let owed: Vec<String> = self.quarantine_starts.owed.iter().cloned().collect();
        for identity in owed {
            if self
                .quarantine_starts
                .retry_at
                .get(&identity)
                .is_some_and(|at| now < *at)
            {
                continue;
            }
            let Some(index) = self.chats.index_of(&identity) else {
                continue;
            };
            let entry = &self.chats[index];
            if entry.chat.archived || entry.chat.deleting {
                self.quarantine_starts.owed.remove(&identity);
                self.quarantine_starts.retry_at.remove(&identity);
                continue;
            }
            if entry.chat.prepared.is_empty() || entry.chat.has_agent_input_ever {
                // Already sent, by this window or another one.
                if entry.chat.has_agent_input_ever || entry.shared.pending_submission.is_some() {
                    self.quarantine_starts.owed.remove(&identity);
                    self.quarantine_starts.retry_at.remove(&identity);
                }
                continue;
            }
            match self.start_prepared_conversation(index) {
                super::super::children::PreparedStartAdmission::Deferred => {
                    self.quarantine_starts
                        .retry_at
                        .insert(identity, now + QUARANTINE_START_RETRY);
                }
                outcome => {
                    let _ = diagnostic_line(format!(
                        "mutator_quarantine_chat_started chat={identity} admitted={}\n",
                        outcome == super::super::children::PreparedStartAdmission::Admitted
                    ));
                    self.quarantine_starts.owed.remove(&identity);
                    self.quarantine_starts.retry_at.remove(&identity);
                }
            }
        }
    }
}

/// Choose row `index` in `chooser`. Choosing the code review's model moves
/// an untouched lens off it, so the two lenses stay independent by default.
fn choose_from_list(dialog: &mut ReviewPrDialog, chooser: ReviewPrChooser, index: usize) {
    match chooser {
        ReviewPrChooser::Repository => {
            dialog.repository = index;
            dialog.error = None;
        }
        ReviewPrChooser::Code => {
            let followed =
                dialog.lens_model == default_lens_model(&dialog.models, dialog.code_model);
            dialog.code_model = index;
            if followed {
                dialog.lens_model = default_lens_model(&dialog.models, index);
            }
        }
        ReviewPrChooser::Lens => dialog.lens_model = index,
    }
}

/// The most a pull request reference may hold: a URL with room to spare.
pub(crate) const MAX_REVIEW_PR_REFERENCE_BYTES: usize = 2048;

impl Mutator {
    pub(crate) fn review_pr_layout(&self, dialog: &ReviewPrDialog) -> crate::ReviewPrLayout {
        crate::review_pr_layout(
            &self.font,
            dialog,
            self.sidebar_width,
            self.width,
            self.height,
        )
    }

    /// What one of the card's controls is called and where it stands, as
    /// a screen reader and the keyboard ring find it.
    pub(crate) fn review_pr_target_geometry(
        &self,
        control: ReviewPrControl,
    ) -> (String, &'static str, Area) {
        let Some(dialog) = self.review_pr.as_ref() else {
            return (String::new(), "panel", Area::default());
        };
        let layout = self.review_pr_layout(dialog);
        let label = crate::review_pr_control_label(dialog, control);
        let (role, area) = match control {
            ReviewPrControl::Mode(ReviewPrMode::PullRequest) => ("tab", layout.mode_pull_request),
            ReviewPrControl::Mode(ReviewPrMode::ExternalRepository) => {
                ("tab", layout.mode_external)
            }
            ReviewPrControl::Reference => ("text_field", layout.reference),
            ReviewPrControl::Chooser(ReviewPrChooser::Code) => ("button", layout.code_model),
            ReviewPrControl::Chooser(ReviewPrChooser::Lens) => ("button", layout.lens_model),
            ReviewPrControl::Chooser(ReviewPrChooser::Repository) => ("button", layout.repository),
            ReviewPrControl::ListItem(index) => (
                "menu_item",
                layout
                    .list
                    .as_ref()
                    .and_then(|(_, rows)| rows.iter().find(|(row, _)| *row == index))
                    .map_or(Area::default(), |(_, area)| *area),
            ),
            ReviewPrControl::Lens => ("checkbox", layout.lens),
            ReviewPrControl::Start => ("button", layout.start),
            ReviewPrControl::Cancel => ("button", layout.cancel),
            ReviewPrControl::CloseList | ReviewPrControl::Card => ("panel", layout.card),
            ReviewPrControl::Shade => ("panel", layout.card),
        };
        (label, role, area)
    }
}
