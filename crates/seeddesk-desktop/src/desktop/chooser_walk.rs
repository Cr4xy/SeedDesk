//! Resolves confined-app file picks before granting link_free access: root-only links resolve
//! silently, user-made links require card confirmation, and only this walk rewrites paths. Runs on
//! unjoined worker threads that nudge poll_chooser_walks (no draw-thread stat, no polling, no
//! reload hang); state lives in PortalFileChooser::pick_check and WaitingQuestionKind::Held bounded
//! by MAX_CHOOSER_CHECKS across reloads.

use super::*;
use std::sync::mpsc;

pub(super) const MAX_CHOOSER_CHECKS: usize = portal::MAX_PORTAL_REQUESTS;

pub(super) const CHECKS_FULL: &str = "SeedDesk is still checking 8 earlier choices. Answer its questions about them, or close the apps that asked, then try again.";
pub(super) const TOO_MANY_LINKS: &str =
    "Too many of these choices are links. Choose the files where they really are.";
pub(super) const WALK_FAILED: &str =
    "SeedDesk could not check what you chose. It may have been moved or removed. Choose again.";
pub(super) const CHOICE_CHANGED: &str =
    "What you chose changed while SeedDesk checked it. Choose again.";
pub(super) const CHOICE_TOO_LARGE: &str = "This selection is too large to hand to the program in one answer. Choose fewer files and try again.";

fn yes() -> bool {
    true
}

/// One row on a chooser pick card: a link the person made, a place that is,
/// lies in or holds SeedDesk's own files, or both.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChosenLink {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) chosen: Vec<u8>,
    pub(super) target: Vec<u8>,
    #[serde(default = "yes")]
    pub(super) link: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) own_files: Option<seeddesk_core::protected_places::Standing>,
}

/// Bounded card rows gathered from walking a confined chooser pick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PickRows {
    pub(super) links: Vec<ChosenLink>,
    pub(super) own_files_more: usize,
    pub(super) own_files_strongest: Option<seeddesk_core::protected_places::Standing>,
}

impl PickRows {
    pub(super) fn is_empty(&self) -> bool {
        self.links.is_empty()
    }
}

/// A pick being checked while its question still holds the slot: the
/// receipts route, whose window waits on its `Choose`, or the paged route,
/// whose window waits on `Status` while the pages stay staged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PickCheck {
    /// The walk this check waits for; any other walk's result is dropped.
    pub(super) walk: u64,
    /// The receipts route's selection, which arrived in one bounded relay
    /// message. The paged route keeps its paths in the staged pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) receipts: Option<Box<ReceiptsPick>>,
    /// The card's rows once the walk found links or SeedDesk places; empty
    /// while it walks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) links: Vec<ChosenLink>,
    /// Whether this pick grants write access (Save, or an editable Open).
    #[serde(default)]
    pub(super) write: bool,
    /// Extra distinct SeedDesk own-files places beyond the stored rows.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) own_files_more: usize,
    /// Strongest standing among all SeedDesk own-files places in the pick when
    /// `own_files_more > 0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) own_files_strongest: Option<seeddesk_core::protected_places::Standing>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReceiptsPick {
    /// The window's `Choose`, answered once the pick is handed on or refused.
    pub(super) window_request: u64,
    pub(super) selection: portal::FileChooserSelection,
    pub(super) receipts: Vec<FileQuestionReceipt>,
}

/// A confined asker's answer, held in the question queue while its pick is
/// checked. The window that chose it has closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HeldAnswer {
    pub(super) request_handle: String,
    pub(super) asker: FileQuestionAsker,
    pub(super) kind: portal::FileChooserKind,
    /// What was chosen, and once walked the real paths.
    pub(super) selection: portal::FileChooserSelection,
    pub(super) filter: usize,
    pub(super) walk: u64,
    pub(super) phase: HeldPhase,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum HeldPhase {
    /// The walk runs; the queue passes over this answer.
    Walking,
    /// The walk found links or SeedDesk places; the card waits its turn.
    Waiting {
        links: Vec<ChosenLink>,
        #[serde(default, skip_serializing_if = "is_zero_usize")]
        own_files_more: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        own_files_strongest: Option<seeddesk_core::protected_places::Standing>,
    },
    /// The card is the question on screen.
    Shown {
        links: Vec<ChosenLink>,
        #[serde(default, skip_serializing_if = "is_zero_usize")]
        own_files_more: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        own_files_strongest: Option<seeddesk_core::protected_places::Standing>,
    },
}

impl HeldAnswer {
    pub(super) fn walking(&self) -> bool {
        self.phase == HeldPhase::Walking
    }

    pub(super) fn shown(&self) -> bool {
        matches!(self.phase, HeldPhase::Shown { .. })
    }

    pub(super) fn valid(&self, application_id: &str) -> bool {
        let (links, own_files_more, own_files_strongest) = match &self.phase {
            HeldPhase::Walking => (&[][..], 0, None),
            HeldPhase::Waiting {
                links,
                own_files_more,
                own_files_strongest,
            }
            | HeldPhase::Shown {
                links,
                own_files_more,
                own_files_strongest,
            } => (
                links.as_slice(),
                *own_files_more,
                own_files_strongest.as_ref(),
            ),
        };
        let paths_valid = !self.selection.paths.is_empty()
            && self
                .selection
                .paths
                .iter()
                .chain(&self.selection.overwrite_approved)
                .all(|path| path_from_bytes(path).is_some());
        self.walk != 0
            && paths_valid
            && valid_links(
                links,
                own_files_more,
                own_files_strongest,
                self.phase != HeldPhase::Walking,
            )
            && match self.asker {
                FileQuestionAsker::Portal => {
                    valid_portal_file_question_handle(&self.request_handle)
                }
                FileQuestionAsker::Application => {
                    self.request_handle == APPLICATION_QUESTION_HANDLE
                        && application_id != MUTATOR_APPLICATION_ID
                        && !matches!(self.kind, portal::FileChooserKind::SaveFiles { .. })
                }
                FileQuestionAsker::Mutator | FileQuestionAsker::DisplayColor => false,
            }
    }
}

fn valid_links(
    links: &[ChosenLink],
    own_files_more: usize,
    own_files_strongest: Option<&seeddesk_core::protected_places::Standing>,
    required: bool,
) -> bool {
    let link_rows = links.iter().filter(|row| row.link).count();
    let own_only_rows = links.iter().filter(|row| !row.link).count();
    (!required || !links.is_empty())
        && link_rows <= seeddesk_core::desktop_protocol::MAX_OPEN_PATH_LINK_QUESTIONS
        && own_only_rows <= MAX_STORED_OWN_FILES_ROWS
        && !own_files_strongest.is_some_and(seeddesk_core::protected_places::Standing::is_free)
        && (own_files_more == 0
            || (own_files_strongest.is_some() && links.iter().any(|row| row.own_files.is_some())))
        && links.iter().all(|link| {
            (link.link || link.own_files.is_some())
                && !link
                    .own_files
                    .as_ref()
                    .is_some_and(seeddesk_core::protected_places::Standing::is_free)
                && (!link.link || path_from_bytes(&link.chosen).is_some())
                && path_from_bytes(&link.target).is_some()
        })
}

pub(super) fn valid_pick_check(chooser: &PortalFileChooser) -> bool {
    let Some(check) = chooser.pick_check.as_ref() else {
        return true;
    };
    chooser.origin.confined_application.is_some()
        && check.walk != 0
        && chooser.acquiring.is_none()
        && chooser.confirming.is_none()
        && valid_links(
            &check.links,
            check.own_files_more,
            check.own_files_strongest.as_ref(),
            false,
        )
        && match check.receipts.as_deref() {
            Some(pick) => {
                chooser.selection_receipts
                    && pick.window_request != 0
                    && pick.window_request != chooser.broker_request
                    && pick.receipts.len() == pick.selection.paths.len()
                    && !pick.selection.paths.is_empty()
                    && pick
                        .selection
                        .paths
                        .iter()
                        .all(|path| path_from_bytes(path).is_some())
            }
            None => {
                chooser.paged_selection
                    && chooser
                        .transfer
                        .as_ref()
                        .is_some_and(|transfer| transfer.phase == FileSelectionPhase::Submitted)
            }
        }
}

pub(super) fn chooser_checks_standing(generation: &GenerationState) -> usize {
    generation
        .portal_questions
        .iter()
        .filter(|question| question.held().is_some())
        .count()
        + usize::from(
            generation
                .portal_file_chooser
                .as_ref()
                .is_some_and(|chooser| chooser.pick_check.is_some()),
        )
}

// ------------------------------------------------------------- the walk itself

/// One place walked: what was chosen, where it really is, whether a link
/// the person made is on the way, and whether it touches SeedDesk's own places.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WalkedPlace {
    pub(super) chosen: Vec<u8>,
    pub(super) walked: Vec<u8>,
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) linked: bool,
    pub(super) own_files: Option<seeddesk_core::protected_places::Standing>,
}

/// A walk's result: every place walked, or nothing when one of them could
/// not be.
pub(super) type WalkOutcome = Result<Vec<WalkedPlace>, ()>;

/// What a pick's walk covers, and what each place is to the pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WalkPlaces {
    pub(super) paths: Vec<Vec<u8>>,
    /// Each place is the folder a Save writes into, so it is judged by where
    /// the saved file lies and not by what else the folder holds.
    pub(super) saved_into: bool,
}

/// The places a pick's walk covers: each chosen path of an Open, and only
/// the folder of a Save, once per folder. A Save's final name stays as it
/// was answered; the grant checks it without following it.
pub(super) fn walk_places<'a>(
    kind: &portal::FileChooserKind,
    paths: impl IntoIterator<Item = &'a Vec<u8>>,
) -> Option<WalkPlaces> {
    let mut places: Vec<Vec<u8>> = Vec::new();
    for path in paths {
        let place = match kind {
            portal::FileChooserKind::OpenFile { .. } => path.clone(),
            portal::FileChooserKind::SaveFile | portal::FileChooserKind::SaveFiles { .. } => {
                let path = path_from_bytes(path)?;
                path.parent()?.as_os_str().as_bytes().to_vec()
            }
        };
        if !places.contains(&place) {
            places.push(place);
        }
    }
    Some(WalkPlaces {
        paths: places,
        saved_into: !matches!(kind, portal::FileChooserKind::OpenFile { .. }),
    })
}

fn walk(places: WalkPlaces) -> WalkOutcome {
    let protected = protected_places();
    let saved_into = places.saved_into;
    places
        .paths
        .into_iter()
        .map(|chosen| {
            let walk = seeddesk_core::link_free::walk_links(Path::new(OsStr::from_bytes(&chosen)))
                .map_err(|_| ())?;
            let (standing, error) = if saved_into {
                protected.standing_of_file_in(&walk)
            } else {
                protected.standing(&walk)
            };
            if let Some(error) = error {
                eprintln!(
                    "desktop: could not read one location record while checking {}: {error:#}",
                    walk.walked.display()
                );
            }
            Ok(WalkedPlace {
                walked: walk.walked.into_os_string().into_vec(),
                device: walk.device,
                inode: walk.inode,
                linked: walk.unplaced.is_some(),
                own_files: (!standing.is_free()).then_some(standing),
                chosen,
            })
        })
        .collect()
}

/// Whether a chooser selection grants write access: every Save, and any Open
/// whose SeedDesk-owned access choice was answered `"editable"`.
pub(super) fn chooser_pick_is_write(
    kind: &portal::FileChooserKind,
    choices: &[(String, String)],
) -> bool {
    match kind {
        portal::FileChooserKind::SaveFile | portal::FileChooserKind::SaveFiles { .. } => true,
        portal::FileChooserKind::OpenFile { .. } => choices
            .iter()
            .any(|(id, value)| id.starts_with("seeddesk-open-access-") && value == "editable"),
    }
}

/// The real path of `path`, a chosen path of a pick of `kind`, and the card
/// row to show the person when a link or one of SeedDesk's own places is hit.
fn walked_path(
    state: &DesktopState,
    confined: Option<&ConfinedApplication>,
    kind: &portal::FileChooserKind,
    write: bool,
    path: &[u8],
    walked: &[WalkedPlace],
) -> Result<(Vec<u8>, Option<ChosenLink>), &'static str> {
    let save = !matches!(kind, portal::FileChooserKind::OpenFile { .. });
    let chosen = path_from_bytes(path).ok_or(WALK_FAILED)?;
    let (place, name) = if save {
        (
            chosen.parent().ok_or(WALK_FAILED)?.as_os_str().as_bytes(),
            Some(chosen.file_name().ok_or(WALK_FAILED)?),
        )
    } else {
        (path, None)
    };
    let found = walked
        .iter()
        .find(|walked| walked.chosen == place)
        .ok_or(WALK_FAILED)?;
    let real = Path::new(OsStr::from_bytes(&found.walked));
    let real = match name {
        Some(name) => real.join(name),
        None => real.to_owned(),
    };
    let real = path_bytes(&real).ok_or(CHOICE_TOO_LARGE)?;
    let mut own_files = found.own_files.clone();
    if own_files.is_some()
        && confined.is_some_and(|app| own_files_covered(state, app, &found.walked, write))
    {
        own_files = None;
    }
    let row = (found.linked || own_files.is_some()).then(|| ChosenLink {
        chosen: if found.linked {
            found.chosen.clone()
        } else {
            Vec::new()
        },
        target: found.walked.clone(),
        link: found.linked,
        own_files: own_files.as_ref().map(standing_without_path),
    });
    Ok((real, row))
}

#[derive(Default)]
struct PickRowCollector {
    links: Vec<ChosenLink>,
    link_rows: usize,
    own_only_rows: usize,
    own_only_bytes: usize,
    own_files_more: usize,
    own_files_strongest: Option<seeddesk_core::protected_places::Standing>,
    seen_own_targets: BTreeSet<Vec<u8>>,
}

impl PickRowCollector {
    /// Gathers card rows for one pick. Link rows keep the strict link bound
    /// (`TOO_MANY_LINKS`); pure own-files rows never refuse on count or size
    /// and instead summarize extra places by count and strongest standing.
    fn note(&mut self, row: Option<ChosenLink>) -> Result<(), &'static str> {
        let Some(row) = row else {
            return Ok(());
        };
        if row.link {
            if self.links.contains(&row) {
                return Ok(());
            }
            if self.link_rows >= seeddesk_core::desktop_protocol::MAX_OPEN_PATH_LINK_QUESTIONS {
                return Err(TOO_MANY_LINKS);
            }
            if let Some(standing) = &row.own_files {
                self.own_files_strongest =
                    stronger_standing(self.own_files_strongest.take(), standing);
                self.seen_own_targets.insert(row.target.clone());
            }
            self.link_rows += 1;
            self.links.push(row);
        } else if let Some(standing) = &row.own_files {
            if !self.seen_own_targets.insert(row.target.clone()) {
                return Ok(());
            }
            self.own_files_strongest = stronger_standing(self.own_files_strongest.take(), standing);
            if self.own_only_rows < MAX_STORED_OWN_FILES_ROWS
                && (self.own_only_rows == 0
                    || self.own_only_bytes.saturating_add(row.target.len())
                        <= MAX_STORED_OWN_FILES_BYTES)
            {
                self.own_only_rows += 1;
                self.own_only_bytes = self.own_only_bytes.saturating_add(row.target.len());
                self.links.push(row);
            } else {
                self.own_files_more = self.own_files_more.saturating_add(1);
            }
        }
        Ok(())
    }

    fn finish(self) -> PickRows {
        PickRows {
            links: self.links,
            own_files_more: self.own_files_more,
            own_files_strongest: (self.own_files_more > 0)
                .then_some(self.own_files_strongest)
                .flatten(),
        }
    }
}

/// The selection with every chosen path replaced by its real one, each
/// overwrite approval following the path it approves, and the rows requiring
/// confirmation.
pub(super) fn walked_selection(
    state: &DesktopState,
    confined: Option<&ConfinedApplication>,
    kind: &portal::FileChooserKind,
    selection: &portal::FileChooserSelection,
    walked: &[WalkedPlace],
) -> Result<(portal::FileChooserSelection, PickRows, bool), &'static str> {
    let write = chooser_pick_is_write(kind, &selection.choices);
    let mut rows = PickRowCollector::default();
    let mut out = selection.clone();
    for path in &mut out.paths {
        let (real, link) = walked_path(state, confined, kind, write, path, walked)?;
        rows.note(link)?;
        *path = real;
    }
    for approved in &mut out.overwrite_approved {
        *approved = walked_path(state, confined, kind, write, approved, walked)?.0;
    }
    Ok((out, rows.finish(), write))
}

/// Paged pages with every path and approval replaced by its real one, and
/// the rows requiring confirmation.
pub(super) fn walk_pages<'a>(
    state: &DesktopState,
    confined: Option<&ConfinedApplication>,
    kind: &portal::FileChooserKind,
    write: bool,
    pages: impl IntoIterator<Item = (&'a mut Vec<Vec<u8>>, &'a mut Vec<Vec<u8>>)>,
    walked: &[WalkedPlace],
) -> Result<PickRows, &'static str> {
    let mut rows = PickRowCollector::default();
    for (paths, replacing) in pages {
        for path in paths.iter_mut() {
            let (real, link) = walked_path(state, confined, kind, write, path, walked)?;
            rows.note(link)?;
            *path = real;
        }
        for approved in replacing.iter_mut() {
            *approved = walked_path(state, confined, kind, write, approved, walked)?.0;
        }
    }
    Ok(rows.finish())
}

/// The receipts of a walked Open with their paths replaced by the real ones,
/// each refused when the object the window opened is not the one walked.
pub(super) fn walked_receipts(
    receipts: &[FileQuestionReceipt],
    walked: &[WalkedPlace],
) -> Result<Vec<FileQuestionReceipt>, &'static str> {
    receipts
        .iter()
        .map(|receipt| {
            let found = walked
                .iter()
                .find(|walked| walked.chosen == receipt.path)
                .ok_or(WALK_FAILED)?;
            if (found.device, found.inode) != (receipt.device, receipt.inode) {
                return Err(CHOICE_CHANGED);
            }
            let mut receipt = receipt.clone();
            receipt.path = found.walked.clone();
            Ok(receipt)
        })
        .collect()
}

struct RunningWalk {
    walk: u64,
    results: mpsc::Receiver<WalkOutcome>,
}

thread_local! {
    /// Never join walk threads; an unanswering folder must not block reload or shutdown.
    static WALKS: RefCell<Vec<RunningWalk>> = const { RefCell::new(Vec::new()) };
}

fn new_walk_id() -> u64 {
    let mut bytes = [0_u8; 8];
    if fs::File::open("/dev/urandom")
        .and_then(|mut random| std::io::Read::read_exact(&mut random, &mut bytes))
        .is_err()
    {
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = seeddesk_core::clock::wall_since_epoch().as_nanos();
        bytes = (u64::try_from(now & u128::from(u64::MAX)).unwrap_or(0) ^ made).to_le_bytes();
    }
    u64::from_le_bytes(bytes).max(1)
}

fn start_walk_as(walk: u64, places: WalkPlaces) -> bool {
    let (sender, results) = mpsc::sync_channel(1);
    #[cfg(test)]
    {
        let started = TEST_WALKS.with(|walks| {
            let mut walks = walks.borrow_mut();
            if walks.refuse_starts {
                return false;
            }
            walks.started.push(TestWalk {
                walk,
                places,
                sender: Some(sender),
            });
            true
        });
        if !started {
            return false;
        }
    }
    #[cfg(not(test))]
    {
        let spawned = std::thread::Builder::new()
            .name("chooser-walk".into())
            .spawn(move || {
                if sender.send(walk_outcome(places)).is_ok() {
                    // The result is an event: the desktop takes it on the
                    // wake this nudge causes.
                    super::transfer_mediation::notify_transfer_turn(
                        &std::sync::atomic::AtomicBool::new(false),
                    );
                }
            });
        if spawned.is_err() {
            return false;
        }
    }
    WALKS.with(|walks| walks.borrow_mut().push(RunningWalk { walk, results }));
    true
}

#[cfg(not(test))]
fn walk_outcome(places: WalkPlaces) -> WalkOutcome {
    walk(places)
}

pub(super) fn start_walk(places: WalkPlaces) -> Option<u64> {
    let walk = new_walk_id();
    start_walk_as(walk, places).then_some(walk)
}

/// After a reload, restarts threads for standing walks under their existing IDs; paged checks lose
/// staged pages across reload and are ended so the window's next Status query receives an
/// interrupted-transfer refusal.
pub(super) fn restart_chooser_walks(state: &mut DesktopState) {
    let mut generation = owned_generation_state(state);
    let running = WALKS.with(|walks| {
        walks
            .borrow()
            .iter()
            .map(|walk| walk.walk)
            .collect::<BTreeSet<_>>()
    });
    let mut restart = Vec::new();
    let mut changed = false;
    if let Some(chooser) = generation.portal_file_chooser.as_mut() {
        let kind = chooser.request.kind.clone();
        match chooser.pick_check.as_ref() {
            Some(check) if check.receipts.is_none() => {
                chooser.pick_check = None;
                changed = true;
            }
            Some(check) if check.links.is_empty() && !running.contains(&check.walk) => {
                let pick = check.receipts.as_deref().expect("a receipts check");
                restart.push((check.walk, walk_places(&kind, &pick.selection.paths)));
            }
            _ => {}
        }
    }
    for question in &generation.portal_questions {
        if let Some(held) = question.held().filter(|held| held.walking()) {
            if !running.contains(&held.walk) {
                restart.push((held.walk, walk_places(&held.kind, &held.selection.paths)));
            }
        }
    }
    if changed {
        write_generation_state(state, generation);
    }
    for (walk, places) in restart {
        let started = places.is_some_and(|places| start_walk_as(walk, places));
        if !started {
            // A walk that cannot start again ends its check at the next
            // event, as a walk that failed does.
            let (_, results) = mpsc::sync_channel(1);
            WALKS.with(|walks| walks.borrow_mut().push(RunningWalk { walk, results }));
        }
    }
}

/// Takes every walk result that has arrived. A walk whose check no longer
/// stands leaves the list with its result channel, so its thread runs on
/// detached and wakes nothing.
fn take_walk_results(standing: &BTreeSet<u64>) -> Vec<(u64, WalkOutcome)> {
    WALKS.with(|walks| {
        let mut walks = walks.borrow_mut();
        let mut taken = Vec::new();
        walks.retain(|walk| {
            if !standing.contains(&walk.walk) {
                return false;
            }
            match walk.results.try_recv() {
                Ok(outcome) => {
                    taken.push((walk.walk, outcome));
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    taken.push((walk.walk, Err(())));
                    false
                }
            }
        });
        taken
    })
}

fn standing_walks(generation: &GenerationState) -> BTreeSet<u64> {
    let mut standing = BTreeSet::new();
    if let Some(check) = generation
        .portal_file_chooser
        .as_ref()
        .and_then(|chooser| chooser.pick_check.as_ref())
        .filter(|check| check.links.is_empty())
    {
        standing.insert(check.walk);
    }
    for question in &generation.portal_questions {
        if let Some(held) = question.held().filter(|held| held.walking()) {
            standing.insert(held.walk);
        }
    }
    standing
}

pub(super) fn poll_chooser_walks(state: &mut DesktopState) -> DesktopAction {
    let standing = standing_walks(&generation_state(state));
    let results = take_walk_results(&standing);
    if results.is_empty() {
        return DesktopAction::None;
    }
    let mut actions = Vec::new();
    for (walk, outcome) in results {
        actions.push(walk_finished(state, walk, outcome));
    }
    desktop_actions(actions)
}

fn walk_finished(state: &mut DesktopState, walk: u64, outcome: WalkOutcome) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    if let Some(index) = generation.portal_questions.iter().position(|question| {
        question
            .held()
            .is_some_and(|held| held.walking() && held.walk == walk)
    }) {
        let action = held_answer_walked(state, &mut generation, index, outcome);
        write_generation_state(state, generation);
        return action;
    }
    let receipts = match generation
        .portal_file_chooser
        .as_ref()
        .and_then(|chooser| chooser.pick_check.as_ref())
    {
        Some(check) if check.walk == walk && check.links.is_empty() => check.receipts.is_some(),
        _ => return DesktopAction::None,
    };
    let action = if receipts {
        receipts_pick_walked(state, &mut generation, outcome)
    } else {
        paged_pick_walked(state, &mut generation, outcome)
    };
    write_generation_state(state, generation);
    action
}

// ------------------------------------------------------------ the three routes

/// The receipts route's walk ended: the pick is handed on, shown on its card,
/// or refused in the window that still waits.
fn receipts_pick_walked(
    state: &DesktopState,
    generation: &mut GenerationState,
    outcome: WalkOutcome,
) -> DesktopAction {
    let (kind, confined, walk, pick) = {
        let chooser = generation
            .portal_file_chooser
            .as_ref()
            .expect("a receipts check");
        let check = chooser.pick_check.as_ref().expect("a receipts check");
        (
            chooser.request.kind.clone(),
            chooser.origin.confined_application.clone(),
            check.walk,
            check.receipts.as_deref().expect("a receipts check").clone(),
        )
    };
    let walked = outcome.map_err(|()| WALK_FAILED).and_then(|walked| {
        let (selection, links, write) =
            walked_selection(state, confined.as_deref(), &kind, &pick.selection, &walked)?;
        let receipts = walked_receipts(&pick.receipts, &walked)?;
        Ok((selection, receipts, links, write))
    });
    let chooser = generation
        .portal_file_chooser
        .as_mut()
        .expect("a receipts check");
    match walked {
        Err(reason) => {
            chooser.pick_check = None;
            chooser_unavailable(pick.window_request, reason)
        }
        Ok((selection, receipts, rows, _)) if rows.is_empty() => {
            chooser.pick_check = None;
            hand_on_selected(generation, pick.window_request, selection, receipts)
        }
        Ok((selection, receipts, rows, write)) => {
            chooser.pick_check = Some(PickCheck {
                walk,
                receipts: Some(Box::new(ReceiptsPick {
                    window_request: pick.window_request,
                    selection,
                    receipts,
                })),
                links: rows.links,
                write,
                own_files_more: rows.own_files_more,
                own_files_strongest: rows.own_files_strongest,
            });
            DesktopAction::None
        }
    }
}

/// The paged route's walk ended: the staged pages hold the real paths and
/// the selection is released, shown on its card, or refused.
fn paged_pick_walked(
    state: &DesktopState,
    generation: &mut GenerationState,
    outcome: WalkOutcome,
) -> DesktopAction {
    let chooser = generation
        .portal_file_chooser
        .as_mut()
        .expect("a paged check");
    let walked = outcome
        .map_err(|()| WALK_FAILED)
        .and_then(|walked| walk_staged_pages(state, chooser, &walked));
    match walked {
        Err(reason) => refuse_checked_selection(chooser, reason),
        Ok((rows, _)) if rows.is_empty() => release_checked_selection(chooser),
        Ok((rows, write)) => {
            let check = chooser.pick_check.as_mut().expect("a paged check");
            check.links = rows.links;
            check.write = write;
            check.own_files_more = rows.own_files_more;
            check.own_files_strongest = rows.own_files_strongest;
            DesktopAction::None
        }
    }
}

fn held_answer_walked(
    state: &DesktopState,
    generation: &mut GenerationState,
    index: usize,
    outcome: WalkOutcome,
) -> DesktopAction {
    let question = &generation.portal_questions[index];
    let held = question.held().expect("a held answer");
    let confined = question.origin.confined_application.as_deref();
    let walked = outcome
        .map_err(|()| WALK_FAILED)
        .and_then(|walked| walked_selection(state, confined, &held.kind, &held.selection, &walked));
    match walked {
        Err(reason) => {
            let question = generation.portal_questions.remove(index);
            refuse_held_answer(&question, reason)
        }
        Ok((selection, rows, _)) if rows.is_empty() => {
            let question = generation.portal_questions.remove(index);
            answer_held(generation, question, selection)
        }
        Ok((selection, rows, _)) => {
            let held = generation.portal_questions[index]
                .held_mut()
                .expect("a held answer");
            held.selection = selection;
            held.phase = HeldPhase::Waiting {
                links: rows.links,
                own_files_more: rows.own_files_more,
                own_files_strongest: rows.own_files_strongest,
            };
            DesktopAction::None
        }
    }
}

fn refuse_held_answer(question: &WaitingPortalQuestion, reason: &str) -> DesktopAction {
    match question.held().map(|held| held.asker) {
        Some(FileQuestionAsker::Application) => {
            file_question_unavailable(question.broker_request, reason)
        }
        _ => portal_refusal(question.broker_request, portal::Refusal::InvalidState),
    }
}

fn answer_held(
    generation: &mut GenerationState,
    question: WaitingPortalQuestion,
    selection: portal::FileChooserSelection,
) -> DesktopAction {
    let WaitingPortalQuestion {
        broker_request,
        application_id,
        application_instance,
        kind: WaitingQuestionKind::Held { answer },
        ..
    } = question
    else {
        unreachable!("only a held answer is answered here");
    };
    if let Err(reason) = chosen_files_fit(answer.asker, &selection) {
        return match answer.asker {
            FileQuestionAsker::Application => file_question_unavailable(broker_request, reason),
            _ => portal_refusal(broker_request, portal::Refusal::Limit),
        };
    }
    deliver_chosen_files(
        generation,
        ChosenFilesAsker {
            asker: answer.asker,
            broker_request,
            request_handle: answer.request_handle,
            application_id,
            application_instance,
            filter: answer.filter,
        },
        selection,
    )
}

// ------------------------------------------------------------------ the card

/// The card a pick through links or into SeedDesk's own places shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChooserLinksQuestion {
    /// The question's broker request.
    pub(super) id: u64,
    pub(super) program: String,
    pub(super) app: Option<ConfinedApplication>,
    pub(super) write: bool,
    pub(super) links: Vec<ChosenLink>,
    pub(super) own_files_more: usize,
    pub(super) own_files_strongest: Option<seeddesk_core::protected_places::Standing>,
}

pub(super) fn confined_program_name(application_id: &str, origin: &DesktopServiceOrigin) -> String {
    match origin.confined_application.as_deref() {
        Some(ConfinedApplication::Sandboxed {
            application_id,
            sandbox_id,
        }) => catalog_applications()
            .iter()
            .find(|application| {
                application.id == *application_id
                    && application.repository.as_deref().is_some_and(|repository| {
                        seeddesk_core::app_sandbox_launch::sandbox_flatpak_app_id(
                            repository,
                            &application.id,
                        ) == *sandbox_id
                    })
            })
            .map_or_else(
                || application_id.clone(),
                |application| application.title.clone(),
            ),
        Some(ConfinedApplication::Flatpak { application_id }) => application_id.clone(),
        _ => application_id.to_owned(),
    }
}

/// Every card standing: the pick of the question in the slot, then the held
/// answer on screen.
pub(super) fn chooser_link_questions(state: &DesktopState) -> Vec<ChooserLinksQuestion> {
    let generation = generation_state(state);
    let mut questions = Vec::new();
    if let Some(chooser) = generation.portal_file_chooser.as_ref() {
        if let Some(check) = chooser
            .pick_check
            .as_ref()
            .filter(|check| !check.links.is_empty())
        {
            questions.push(ChooserLinksQuestion {
                id: chooser.broker_request,
                program: confined_program_name(&chooser.application_id, &chooser.origin),
                app: chooser.origin.confined_application.as_deref().cloned(),
                write: check.write,
                links: check.links.clone(),
                own_files_more: check.own_files_more,
                own_files_strongest: check.own_files_strongest.clone(),
            });
        }
    }
    for question in &generation.portal_questions {
        if let Some(held) = question.held() {
            if let HeldPhase::Shown {
                links,
                own_files_more,
                own_files_strongest,
            } = &held.phase
            {
                questions.push(ChooserLinksQuestion {
                    id: question.broker_request,
                    program: confined_program_name(&question.application_id, &question.origin),
                    app: question.origin.confined_application.as_deref().cloned(),
                    write: chooser_pick_is_write(&held.kind, &held.selection.choices),
                    links: links.clone(),
                    own_files_more: *own_files_more,
                    own_files_strongest: own_files_strongest.clone(),
                });
            }
        }
    }
    questions
}

/// Carries out the person's answer on a card: Allow / Give access hands the
/// pick on with its real paths (and **Always allow** keeps each own-files row
/// when no link row is present and nothing was summarized); Don't allow /
/// Cancel ends the question.
pub(super) fn decide_chooser_links(
    state: &mut DesktopState,
    id: u64,
    choice: seeddesk_core::camera_portal::CameraConsentChoice,
) -> DesktopAction {
    let allow = camera_choice_grants(choice);
    let remember = choice == seeddesk_core::camera_portal::CameraConsentChoice::RememberAllow;
    let mut generation = owned_generation_state(state);
    if let Some(index) = generation.portal_questions.iter().position(|question| {
        question.broker_request == id && question.held().is_some_and(HeldAnswer::shown)
    }) {
        let question = generation.portal_questions.remove(index);
        let to_keep = if remember {
            let held = question.held().expect("a held answer");
            let write = chooser_pick_is_write(&held.kind, &held.selection.choices);
            let (links, own_files_more) = match &held.phase {
                HeldPhase::Shown {
                    links,
                    own_files_more,
                    ..
                } => (links.as_slice(), *own_files_more),
                _ => (&[][..], 0),
            };
            (own_files_more == 0 && !links.iter().any(|row| row.link))
                .then(|| {
                    question
                        .origin
                        .confined_application
                        .as_deref()
                        .cloned()
                        .map(|app| {
                            let targets: Vec<Vec<u8>> = links
                                .iter()
                                .filter(|row| row.own_files.is_some())
                                .map(|row| row.target.clone())
                                .collect();
                            (app, targets, write)
                        })
                })
                .flatten()
        } else {
            None
        };
        let action = if allow {
            let selection = question.held().expect("a held answer").selection.clone();
            answer_held(&mut generation, question, selection)
        } else {
            question.refuse(portal::Refusal::Cancelled)
        };
        write_generation_state(state, generation);
        if let Some((app, targets, write)) = to_keep {
            for target in targets {
                keep_own_files(state, app.clone(), target, write);
            }
        }
        return action;
    }
    if !generation
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| {
            chooser.broker_request == id
                && chooser
                    .pick_check
                    .as_ref()
                    .is_some_and(|check| !check.links.is_empty())
        })
    {
        return DesktopAction::None;
    }
    let to_keep = if remember {
        let chooser = generation
            .portal_file_chooser
            .as_ref()
            .expect("the card's question");
        let check = chooser.pick_check.as_ref().expect("the card's check");
        (check.own_files_more == 0 && !check.links.iter().any(|row| row.link))
            .then(|| {
                chooser
                    .origin
                    .confined_application
                    .as_deref()
                    .cloned()
                    .map(|app| {
                        let targets: Vec<Vec<u8>> = check
                            .links
                            .iter()
                            .filter(|row| row.own_files.is_some())
                            .map(|row| row.target.clone())
                            .collect();
                        (app, targets, check.write)
                    })
            })
            .flatten()
    } else {
        None
    };
    let action = if !allow {
        let chooser = generation
            .portal_file_chooser
            .take()
            .expect("the card's question");
        let window = chooser.window;
        let mut actions = vec![retire_file_question(chooser, portal::Refusal::Cancelled)];
        actions.extend(close_the_question_window(state, &mut generation, window));
        desktop_actions(actions)
    } else {
        let chooser = generation
            .portal_file_chooser
            .as_mut()
            .expect("the card's question");
        match chooser.pick_check.take().and_then(|check| check.receipts) {
            Some(pick) => hand_on_selected(
                &mut generation,
                pick.window_request,
                pick.selection,
                pick.receipts,
            ),
            None => release_checked_selection(chooser),
        }
    };
    write_generation_state(state, generation);
    if let Some((app, targets, write)) = to_keep {
        for target in targets {
            keep_own_files(state, app.clone(), target, write);
        }
    }
    action
}

#[cfg(test)]
struct TestWalk {
    walk: u64,
    places: WalkPlaces,
    sender: Option<mpsc::SyncSender<WalkOutcome>>,
}

#[cfg(test)]
#[derive(Default)]
struct TestWalks {
    started: Vec<TestWalk>,
    refuse_starts: bool,
}

#[cfg(test)]
thread_local! {
    /// Under test no walk thread starts: each walk waits here for its test
    /// to complete it by hand, so no test depends on when a thread finishes.
    static TEST_WALKS: RefCell<TestWalks> = RefCell::new(TestWalks::default());
}

/// The walks started on this test's thread, oldest first: identity and the
/// places each walks.
#[cfg(test)]
pub(super) fn test_walks() -> Vec<(u64, Vec<Vec<u8>>)> {
    TEST_WALKS.with(|walks| {
        walks
            .borrow()
            .started
            .iter()
            .map(|walk| (walk.walk, walk.places.paths.clone()))
            .collect()
    })
}

#[cfg(test)]
pub(super) fn complete_test_walk(walk: u64, outcome: WalkOutcome) {
    TEST_WALKS.with(|walks| {
        let mut walks = walks.borrow_mut();
        let started = walks
            .started
            .iter_mut()
            .find(|started| started.walk == walk)
            .expect("the walk was started");
        if let Some(sender) = started.sender.take() {
            // A walk whose check is gone has no receiver; its result is
            // dropped as a real thread's is.
            let _ = sender.send(outcome);
        }
    });
}

/// Completes the walk started last as its thread would: on the real files, by
/// this test's protected places.
#[cfg(test)]
pub(super) fn run_latest_test_walk() {
    let (id, places) = TEST_WALKS.with(|walks| {
        let walks = walks.borrow();
        let latest = walks.started.last().expect("a walk was started");
        (latest.walk, latest.places.clone())
    });
    complete_test_walk(id, walk(places));
}

/// Makes every further walk fail to start, as a thread that cannot be
/// spawned does.
#[cfg(test)]
pub(super) fn refuse_walk_starts_for_test(refuse: bool) {
    TEST_WALKS.with(|walks| walks.borrow_mut().refuse_starts = refuse);
}

/// Forgets every walk of this test's thread, as a new desktop process has
/// none.
#[cfg(test)]
pub(super) fn reset_walks_for_test() {
    TEST_WALKS.with(|walks| *walks.borrow_mut() = TestWalks::default());
    WALKS.with(|walks| walks.borrow_mut().clear());
}

/// The walk of `places` as it would find them, each walking to itself
/// unless `walked` names its real place and whether a link the person made
/// leads there.
#[cfg(test)]
pub(super) fn test_walk_outcome(places: &[Vec<u8>], walked: &[(&str, &str, bool)]) -> WalkOutcome {
    let rows: Vec<_> = walked
        .iter()
        .map(|&(from, to, linked)| (from, to, linked, None))
        .collect();
    test_walk_outcome_with_standing(places, &rows)
}

/// Like [`test_walk_outcome`], also marking each place's standing with respect
/// to SeedDesk's own places.
#[cfg(test)]
pub(super) fn test_walk_outcome_with_standing(
    places: &[Vec<u8>],
    walked: &[(
        &str,
        &str,
        bool,
        Option<seeddesk_core::protected_places::Standing>,
    )],
) -> WalkOutcome {
    Ok(places
        .iter()
        .enumerate()
        .map(|(index, chosen)| {
            let found = walked
                .iter()
                .find(|(from, _, _, _)| from.as_bytes() == chosen.as_slice());
            WalkedPlace {
                chosen: chosen.clone(),
                walked: found
                    .map_or_else(|| chosen.clone(), |(_, to, _, _)| to.as_bytes().to_vec()),
                device: 1,
                inode: u64::try_from(index).unwrap_or(0) + 1,
                linked: found.is_some_and(|(_, _, linked, _)| *linked),
                own_files: found.and_then(|(_, _, _, standing)| standing.clone()),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_core_walk_finds_a_plain_path_where_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(folder.path()).unwrap();
        let chosen = real.as_os_str().as_bytes().to_vec();
        let opened = |paths| WalkPlaces {
            paths,
            saved_into: false,
        };
        let outcome = walk(opened(vec![chosen.clone()])).unwrap();
        assert_eq!(outcome[0].walked, chosen);
        assert!(!outcome[0].linked);
        assert!(outcome[0].own_files.is_none());
        assert!(walk(opened(vec![b"/nonexistent-chooser-walk/x".to_vec()])).is_err());
    }
}
