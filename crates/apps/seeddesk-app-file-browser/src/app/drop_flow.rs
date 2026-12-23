//! One drop retains one owner through file work and explicit continuation.
use super::{ui, App, Clip, DropAction, DropTarget, Request, Target};
use crate::pinned::{At, Change};
use crate::remote_places::{FileRequestPolicy, FileRequestRefusal};
use seeddesk_app_ui::clipboard::OutOfMemory;
use std::path::PathBuf;
use std::sync::Arc;

/// The request and its verdict stay sealed together from preparation to admission.
struct PreparedFileRequest {
    request: Option<Request>,
    policy: FileRequestPolicy,
    refusal: Option<FileRequestRefusal>,
}

impl PreparedFileRequest {
    fn new(request: Request, policy: FileRequestPolicy) -> Self {
        let refusal = policy.refusal(&request);
        Self {
            request: Some(request),
            policy,
            refusal,
        }
    }

    fn paths(&self) -> &[PathBuf] {
        match self.request.as_ref() {
            Some(Request::Copy { from, .. } | Request::Move { from, .. }) => {
                std::slice::from_ref(from)
            }
            Some(
                Request::CopyMany { from, .. }
                | Request::MoveMany { from, .. }
                | Request::DeleteMany { paths: from },
            ) => from,
            None => &[],
            _ => unreachable!("a prepared ordinary file request"),
        }
    }

    fn destination(&self) -> &std::path::Path {
        match self
            .request
            .as_ref()
            .expect("an unconsumed prepared request")
        {
            Request::Copy { into, .. }
            | Request::Move { into, .. }
            | Request::CopyMany { into, .. }
            | Request::MoveMany { into, .. } => into,
            Request::DeleteMany { .. } => std::path::Path::new(crate::trash::VIEW),
            _ => unreachable!("a prepared ordinary file request"),
        }
    }
}

/// One paste retains the destination, historical policy and cached selection it read.
#[derive(Clone)]
pub struct PastePreparation {
    into: PathBuf,
    policy: FileRequestPolicy,
    cached: Option<Arc<Clip>>,
}

pub struct PreparedPaste {
    file: PreparedFileRequest,
    cached: Option<Arc<Clip>>,
    cached_matches: bool,
    cut: bool,
    waiting: Option<ui::Presented>,
}

impl PastePreparation {
    pub fn inline(&self) -> bool {
        self.policy.empty()
    }

    pub fn prepare(self, clip: Clip) -> Box<PreparedPaste> {
        let cached_matches = self.cached.as_deref().is_none_or(|held| held == &clip);
        let cut = clip.cut;
        let (request, waiting) = super::paste_request_and_waiting(clip, self.into);
        Box::new(PreparedPaste {
            file: PreparedFileRequest::new(request, self.policy),
            cached: self.cached,
            cached_matches,
            cut,
            waiting: Some(waiting.into()),
        })
    }
}

impl PreparedPaste {
    pub fn cut(&self) -> bool {
        self.cut
    }
    pub fn paths(&self) -> &[PathBuf] {
        self.file.paths()
    }
}

/// The destination and action captured before a drop's list arrives.
#[derive(Clone, Debug)]
pub struct DropPreparation {
    target: DropTarget,
    action: DropAction,
    policy: FileRequestPolicy,
}

/// A decoded drop and its complete presentation, prepared together off-window.
pub struct PreparedDrop {
    file: PreparedFileRequest,
    preparation: DropPreparation,
    presentation: ui::Presented,
    in_place: bool,
    /// The folders to pin, of a drop between the pinned folders. It asks for
    /// no file work at all.
    pins: Option<Vec<PathBuf>>,
}

impl PreparedDrop {
    pub fn paths(&self) -> &[PathBuf] {
        self.file.paths()
    }
}

impl DropPreparation {
    pub fn inline(&self) -> bool {
        // Which of them are folders is asked of the disk.
        self.policy.empty() && !self.target.pins()
    }

    /// Only folders can be pinned, and only ones that can be there another
    /// day. Whatever else was carried along stays where it is, as they do.
    fn prepare_pins(self, paths: Vec<PathBuf>) -> Box<PreparedDrop> {
        let folders = paths
            .into_iter()
            .filter(|path| super::pinned_flow::lasting(&self.policy, path) && path.is_dir())
            .collect();
        Box::new(PreparedDrop {
            file: PreparedFileRequest {
                request: None,
                policy: self.policy.clone(),
                refusal: None,
            },
            preparation: self,
            presentation: ui::Presented::from(String::new()),
            in_place: false,
            pins: Some(folders),
        })
    }

    /// Files dropped on the Trash are moved to Trash, each to its own
    /// volume's Trash with the record that restores it, exactly as Move to
    /// Trash does for chosen files.
    fn prepare_trash(self, paths: Vec<PathBuf>) -> Box<PreparedDrop> {
        let presentation = super::trash_move_waiting(&paths);
        Box::new(PreparedDrop {
            file: PreparedFileRequest::new(Request::DeleteMany { paths }, self.policy.clone()),
            preparation: self,
            presentation: presentation.into(),
            in_place: false,
            pins: None,
        })
    }

    pub fn prepare(self, mut paths: Vec<PathBuf>) -> Result<Box<PreparedDrop>, OutOfMemory> {
        if self.target.trash() {
            return Ok(self.prepare_trash(paths));
        }
        if self.target.pins() {
            return Ok(self.prepare_pins(paths));
        }
        // What already lies in the target needs no move; the rest still goes.
        // With nothing left to move, the drop is given back whole.
        let moving = self.action == DropAction::Move;
        let there = |path: &PathBuf| path.parent() == Some(self.target.into.as_path());
        let in_place = moving && !paths.is_empty() && paths.iter().all(there);
        if moving && !in_place {
            paths.retain(|path| !there(path));
        }
        let mut names = Vec::new();
        names
            .try_reserve_exact(paths.len())
            .map_err(|_| OutOfMemory)?;
        for path in &paths {
            names.push(crate::files::display_name(path));
        }
        let destination = self.target.into.display().to_string();
        let length = names.iter().try_fold(
            destination.len().checked_add(1).ok_or(OutOfMemory)?,
            |length, name| {
                length
                    .checked_add(name.len())
                    .and_then(|length| length.checked_add(1))
                    .ok_or(OutOfMemory)
            },
        )?;
        let mut detail = String::new();
        detail.try_reserve_exact(length).map_err(|_| OutOfMemory)?;
        for (index, name) in names.iter().enumerate() {
            if index != 0 {
                detail.push('\n');
            }
            detail.push_str(name);
        }
        detail.push('\n');
        detail.push_str(&destination);
        let (name_key, count_key) = match self.action {
            DropAction::Move => ("Moving {name} into {destination}…", "drop.move.count"),
            DropAction::Copy => ("Copying {name} into {destination}…", "drop.copy.count"),
        };
        let presentation = ui::target_presented(
            name_key,
            count_key,
            &names,
            &[("destination", &self.target.name)],
            "File operation information",
            detail,
        );
        let request = match self.action {
            DropAction::Copy => Request::CopyMany {
                from: paths,
                into: self.target.into.clone(),
            },
            DropAction::Move => Request::MoveMany {
                from: paths,
                into: self.target.into.clone(),
            },
        };
        Ok(Box::new(PreparedDrop {
            file: PreparedFileRequest::new(request, self.policy.clone()),
            preparation: self,
            presentation,
            in_place,
            pins: None,
        }))
    }
}

pub(super) struct DropWork {
    owner: u64,
    active: u64,
    waiting: bool,
    result: Option<bool>,
}

impl App {
    pub fn paste_preparation(&self) -> Option<PastePreparation> {
        Some(PastePreparation {
            into: self.window_file_paste.clone()?,
            policy: self.remote.file_request_policy(),
            cached: self.clip.clone(),
        })
    }

    fn prepared_file_current(&mut self, file: &PreparedFileRequest) -> bool {
        if !file.policy.same_source(&self.remote.file_request_policy()) {
            self.prepared_files_changed();
            return false;
        }
        true
    }

    fn prepared_files_changed(&mut self) {
        self.notice.say(crate::status_line::Words::trouble(
            "The file or device list changed. Paste or drop the files again.",
        ));
    }

    fn admit_prepared_file(&mut self, file: &mut PreparedFileRequest) -> bool {
        if !self.prepared_file_current(file) {
            return false;
        }
        if let Some(refusal) = file.refusal {
            self.file_request_refused(refusal);
            return false;
        }
        let Some(request) = file.request.take() else {
            return false;
        };
        file.request = self.ask_admitted_remote(request);
        file.request.is_none()
    }

    /// Keep the answer intact for retirement even after its paths move into work.
    pub fn adopt_prepared_paste(&mut self, prepared: &mut PreparedPaste) -> bool {
        let Some(into) = self.window_file_paste.take() else {
            return false;
        };
        if prepared.file.request.is_none() {
            return false;
        }
        let same_cache = match (&self.clip, &prepared.cached) {
            (Some(current), Some(held)) => Arc::ptr_eq(current, held),
            (None, None) => true,
            _ => false,
        };
        if into != prepared.file.destination()
            || !same_cache
            || !self.prepared_file_current(&prepared.file)
        {
            self.prepared_files_changed();
            return false;
        }
        if !prepared.cached_matches {
            self.clear_clip();
        }
        if self.working() {
            return false;
        }
        let count = prepared.file.paths().len();
        if count == 0 {
            self.say_quiet_key("There are no files on the clipboard to paste.");
            return false;
        }
        if !self.admit_prepared_file(&mut prepared.file) {
            return false;
        }
        self.set_busy_owned(prepared.waiting.take().expect("one prepared paste"));
        self.busy_progress = (count != 1).then_some(0);
        self.busy_device = None;
        if prepared.cut {
            self.clear_clip();
        }
        true
    }

    /// Snapshot the existing landing, without cloning any payload paths.
    pub fn drop_preparation(&self) -> Option<DropPreparation> {
        self.dropping
            .as_ref()
            .map(|(target, action)| DropPreparation {
                target: target.clone(),
                action: *action,
                policy: self.remote.file_request_policy(),
            })
    }

    /// Adopt a worker-prepared drop, or return all unconsumed ownership.
    pub fn adopt_prepared_drop(
        &mut self,
        mut prepared: Box<PreparedDrop>,
    ) -> Result<u64, Box<PreparedDrop>> {
        let matches = self.dropping.as_ref().is_some_and(|(target, action)| {
            target == &prepared.preparation.target && action == &prepared.preparation.action
        });
        if self.drop_work.is_some() || !matches {
            return Err(prepared);
        }
        self.dropping = None;
        if let Some(folders) = prepared.pins.take() {
            return self.adopt_pins(folders, &prepared).ok_or(prepared);
        }
        if !self.prepared_file_current(&prepared.file) || prepared.in_place {
            return Err(prepared);
        }
        if self.working() {
            return Err(prepared);
        }
        if prepared.file.paths().is_empty() {
            self.say_trouble_key("What was dropped there is not a file that can be moved.");
            return Err(prepared);
        }
        if !self.admit_prepared_file(&mut prepared.file) {
            return Err(prepared);
        }
        let presentation = std::mem::replace(
            &mut prepared.presentation,
            ui::Presented::from(String::new()),
        );
        self.set_busy_owned(presentation);
        self.busy_progress = Some(0);
        self.busy_device = None;
        let identity = self
            .pending_file_identity()
            .expect("a drop was admitted as file work");
        self.drop_work = Some(DropWork {
            owner: identity,
            active: identity,
            waiting: false,
            result: None,
        });
        Ok(identity)
    }

    /// Pin what was dropped between the pinned folders. It is taken at once:
    /// the files stay where they are, so their window has nothing to wait for.
    fn adopt_pins(&mut self, folders: Vec<PathBuf>, prepared: &PreparedDrop) -> Option<u64> {
        let Some(Target::PinnedGap(before)) = prepared.preparation.target.mark else {
            return None;
        };
        if folders.is_empty() {
            self.take_pins(false);
            self.say_trouble_key("pinned.only_folders");
            return None;
        }
        self.change_pins(Change::Pin {
            paths: folders,
            at: before.map_or(At::End, At::Before),
        });
        let identity = super::next_foreground_identity();
        self.drop_work = Some(DropWork {
            owner: identity,
            active: identity,
            waiting: false,
            result: Some(true),
        });
        Some(identity)
    }

    /// Consume the terminal receipt once. Consent and progress never produce
    /// it; failure can include a completed prefix, described by the file result.
    pub fn take_drop_receipt(&mut self) -> Option<(u64, bool)> {
        let held = self.drop_work.as_ref()?;
        let result = held.result?;
        let owner = held.owner;
        self.drop_work = None;
        Some((owner, result))
    }

    pub(crate) fn drop_needs_input(&mut self, identity: u64) {
        if let Some(held) = &mut self.drop_work {
            if held.active == identity && held.result.is_none() {
                held.waiting = true;
            }
        }
    }

    pub(crate) fn continue_drop(&mut self, previous: u64, next: Option<u64>) {
        if let Some(held) = &mut self.drop_work {
            if held.active == previous && held.waiting && held.result.is_none() {
                match next {
                    Some(identity) => {
                        held.active = identity;
                        held.waiting = false;
                    }
                    None => held.result = Some(false),
                }
            }
        }
    }

    pub(crate) fn complete_drop(&mut self, identity: u64, success: bool) {
        if let Some(held) = &mut self.drop_work {
            if held.active == identity && held.result.is_none() {
                held.result = Some(success);
            }
        }
    }

    /// Closing or rejecting the originating offer retires its authority even
    /// when the file worker must finish to report a partial result.
    pub fn abandon_drop(&mut self) {
        if self
            .dropping
            .take()
            .is_some_and(|(target, _)| target.pins())
        {
            self.take_pins(false);
        }
        let active = self.drop_work.as_ref().map(|held| held.active);
        if let Some(held) = &mut self.drop_work {
            held.result = Some(false);
        }
        if active.is_some() && active == self.pending_file_identity() {
            self.cancel_file_operation();
        }
    }

    pub(crate) fn unconfirmed_drop(&mut self) {
        if let Some(held) = &mut self.drop_work {
            if held.result.is_none() {
                held.result = Some(false);
            }
        }
    }
}

#[cfg(test)]
#[path = "drop_flow_tests.rs"]
mod tests;
