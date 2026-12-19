// Broker-owned history keeps `clipboard_backup_mime_types` for copies not marked secret,
// password-hinted, from password/PIN/sensitive fields, or made while locked; current selection
// stays in memory until replaced (so clearing leaves nothing on disk).
// Copies publish via single-writer atomic rename into one private dir per copy, bounded to <=
// size/100 while leaving >= max(size/50, 1 GiB) free; copies exceeding the whole budget stay in
// memory only.

use super::*;
use crate::desktop_protocol::{
    ClipboardHistoryEntry, ClipboardHistoryFailureKind, ClipboardHistoryForget,
    ClipboardHistoryKind, ClipboardHistoryPolicy, ClipboardHistorySource,
    MAX_CLIPBOARD_HISTORY_IDENTITY_LENGTH, MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES,
};
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
    ContentHint, ContentPurpose,
};
use smithay::wayland::text_input::TextInputSeat;
use std::sync::mpsc;

/// Every form of one copy, by the media types it answers to.
pub(super) type ClipboardHistoryContents = Arc<BTreeMap<String, Arc<ClipboardPayload>>>;

const CLIPBOARD_HISTORY_RECORD_VERSION: u32 = 1;
/// The largest record this broker reads back. A record names the copy's
/// forms and carries its bounded preview; anything larger was not written by
/// this broker.
const MAX_CLIPBOARD_HISTORY_RECORD_BYTES: u64 = 64 * 1024;
const CLIPBOARD_HISTORY_RECORD: &str = "entry.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRecord {
    version: u32,
    entry: ClipboardHistoryEntry,
    /// When it was last copied or put back, in milliseconds since the Unix
    /// epoch: the history is ordered by this, newest first.
    used: u64,
    forms: Vec<StoredForm>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredForm {
    mime_types: Vec<String>,
    file: String,
    length: u64,
}

/// How large the filesystem holding the history is and how much of it this
/// account may still fill, both in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HistoryFilesystem {
    pub(super) size: u64,
    pub(super) available: u64,
}

impl HistoryFilesystem {
    fn budget(self) -> u64 {
        self.size / 100
    }

    /// The free space a kept copy never leaves less of: a fiftieth of the
    /// filesystem, and at least 1 GiB, so the history never takes the room
    /// the rest of the account needs.
    fn floor(self) -> u64 {
        (self.size / 50).max(1 << 30)
    }
}

pub(super) type MeasureHistoryFilesystem =
    Arc<dyn Fn(&fs::File) -> io::Result<HistoryFilesystem> + Send + Sync>;

fn measure_history_filesystem(directory: &fs::File) -> io::Result<HistoryFilesystem> {
    let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the open directory and the complete output slot are valid for
    // fstatvfs.
    if unsafe { libc::fstatvfs(directory.as_raw_fd(), space.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful fstatvfs initialized the complete record.
    let space = unsafe { space.assume_init() };
    Ok(HistoryFilesystem {
        size: space.f_blocks.saturating_mul(space.f_frsize),
        available: space.f_bavail.saturating_mul(space.f_frsize),
    })
}

/// Measures the filesystem `directory` is on, or the one it will be made on
/// while it does not exist yet.
fn measure_history_directory(
    directory: &Path,
    measure: &MeasureHistoryFilesystem,
) -> io::Result<HistoryFilesystem> {
    let mut path = directory;
    loop {
        match fs::File::open(path) {
            Ok(opened) => return measure(&opened),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                path = path.parent().ok_or(error)?;
            }
            Err(error) => return Err(error),
        }
    }
}

fn stored_bytes(record: &StoredRecord) -> u64 {
    record
        .forms
        .iter()
        .fold(0u64, |bytes, form| bytes.saturating_add(form.length))
}

fn require_history_room(filesystem: HistoryFilesystem, length: u64) -> io::Result<()> {
    if filesystem.available.saturating_sub(length) < filesystem.floor() {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "keeping this copy would leave too little free disk space",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct Kept {
    entry: ClipboardHistoryEntry,
    used: u64,
}

/// A copy held in memory: the one on the clipboard now, or one just replaced
/// whose replacement has not yet shown whether it was a real copy.
struct Held {
    entry: ClipboardHistoryEntry,
    used: u64,
    contents: ClipboardHistoryContents,
}

enum ClipboardHistoryJob {
    Save {
        record: StoredRecord,
        contents: ClipboardHistoryContents,
    },
    Touch {
        record: StoredRecord,
    },
    Forget {
        entries: Vec<u64>,
    },
    ForgetAll,
}

pub(super) enum ClipboardHistoryOutcome {
    Saved { entry: u64, result: Result<()> },
    Forgotten { result: Result<()> },
    Touched { entry: u64, result: Result<()> },
}

pub(super) struct ClipboardHistory {
    directory: Option<PathBuf>,
    /// Copies written to disk or being written, newest first.
    kept: Vec<Kept>,
    /// Records read at startup, by entry, so a put-back copy's forms are known.
    records: BTreeMap<u64, StoredRecord>,
    current: Option<Held>,
    /// A replaced copy and the clipboard revision whose outcome decides it.
    superseded: Option<(u64, Held)>,
    /// The clipboard revision being captured and the program behind it, when
    /// that copy may be kept.
    candidate: Option<(u64, ClipboardHistorySource)>,
    next_entry: u64,
    jobs: Option<mpsc::Sender<ClipboardHistoryJob>>,
    measure: MeasureHistoryFilesystem,
    /// The most every kept copy together may hold, in bytes, as last measured:
    /// absent until the filesystem has been measured once.
    budget: Option<u64>,
}

impl Default for ClipboardHistory {
    fn default() -> Self {
        Self {
            directory: None,
            kept: Vec::new(),
            records: BTreeMap::new(),
            current: None,
            superseded: None,
            candidate: None,
            next_entry: 1,
            jobs: None,
            measure: Arc::new(measure_history_filesystem),
            budget: None,
        }
    }
}

impl ClipboardHistory {
    /// Opens `directory`, loads every complete prior copy (one directory listing + one small record
    /// per copy, run once before the first frame like the desktop store), and starts its writer.
    pub(super) fn open(
        directory: PathBuf,
        outcomes: channel::Sender<ClipboardHistoryOutcome>,
    ) -> Self {
        Self::open_measured(directory, outcomes, Arc::new(measure_history_filesystem))
    }

    pub(super) fn open_measured(
        directory: PathBuf,
        outcomes: channel::Sender<ClipboardHistoryOutcome>,
        measure: MeasureHistoryFilesystem,
    ) -> Self {
        let mut history = Self {
            measure,
            ..Self::default()
        };
        match load_clipboard_history(&directory) {
            Ok(records) => {
                for record in records {
                    history.next_entry = history.next_entry.max(record.entry.entry + 1);
                    history.kept.push(Kept {
                        entry: record.entry.clone(),
                        used: record.used,
                    });
                    history.records.insert(record.entry.entry, record);
                }
                history
                    .kept
                    .sort_by_key(|kept| std::cmp::Reverse(kept.used));
            }
            Err(error) => warn!(
                event = "clipboard_history_unreadable",
                error = %format_args!("{error:#}"),
                "earlier kept copies are not shown; they stay on disk"
            ),
        }
        history.directory = Some(directory.clone());
        history.measure_budget();
        let (jobs, received) = mpsc::channel();
        let worker_directory = directory;
        let worker_measure = Arc::clone(&history.measure);
        match seeddesk_wait::spawn(
            thread::Builder::new().name("seeddesk-clipboard-history".to_owned()),
            move || {
                run_clipboard_history_writer(
                    &worker_directory,
                    &worker_measure,
                    &received,
                    &outcomes,
                );
            },
        ) {
            Ok(_) => history.jobs = Some(jobs),
            Err(error) => warn!(
                event = "clipboard_history_writer_failed",
                %error,
                "new copies are not kept"
            ),
        }
        history
    }

    /// Measures the filesystem again for the history's byte budget. A failed
    /// measurement keeps the budget last measured.
    fn measure_budget(&mut self) {
        let Some(directory) = &self.directory else {
            return;
        };
        match measure_history_directory(directory, &self.measure) {
            Ok(filesystem) => self.budget = Some(filesystem.budget()),
            Err(error) => warn!(
                event = "clipboard_history_unmeasured",
                %error,
                "the clipboard history keeps its last known size limit"
            ),
        }
    }

    /// The history as the desktop state reports it, newest first.
    pub(super) fn entries(&self) -> Vec<ClipboardHistoryEntry> {
        self.current
            .iter()
            .map(|held| held.entry.clone())
            .chain(self.superseded.iter().map(|(_, held)| held.entry.clone()))
            .chain(self.kept.iter().map(|kept| kept.entry.clone()))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    fn records_anything(&self, policy: &ClipboardHistoryPolicy) -> bool {
        policy.keep > 0 && self.jobs.is_some()
    }

    fn allocate_entry(&mut self) -> u64 {
        let entry = self.next_entry;
        self.next_entry = self.next_entry.saturating_add(1);
        entry
    }

    fn commit(&mut self, policy: &ClipboardHistoryPolicy, held: Held) -> bool {
        if !self.records_anything(policy) {
            return false;
        }
        let mut forms: Vec<StoredForm> = Vec::new();
        let mut written: Vec<(*const ClipboardPayload, usize)> = Vec::new();
        for (mime_type, payload) in held.contents.iter() {
            let pointer = Arc::as_ptr(payload);
            if let Some((_, index)) = written.iter().find(|(seen, _)| *seen == pointer) {
                if let Some(form) = forms.get_mut(*index) {
                    form.mime_types.push(mime_type.clone());
                }
                continue;
            }
            written.push((pointer, forms.len()));
            forms.push(StoredForm {
                mime_types: vec![mime_type.clone()],
                file: format!("form-{}", forms.len()),
                length: payload.len(),
            });
        }
        let record = StoredRecord {
            version: CLIPBOARD_HISTORY_RECORD_VERSION,
            entry: held.entry.clone(),
            used: held.used,
            forms,
        };
        self.measure_budget();
        if self
            .budget
            .is_some_and(|budget| stored_bytes(&record) > budget)
        {
            info!(
                event = "clipboard_history_refused",
                reason = "larger_than_history",
                "a copy larger than the whole clipboard history is kept only while it is on the clipboard"
            );
            return false;
        }
        let Some(jobs) = &self.jobs else {
            return false;
        };
        if jobs
            .send(ClipboardHistoryJob::Save {
                record: record.clone(),
                contents: held.contents,
            })
            .is_err()
        {
            return false;
        }
        self.records.insert(record.entry.entry, record);
        self.kept.insert(
            0,
            Kept {
                entry: held.entry,
                used: held.used,
            },
        );
        self.kept.sort_by_key(|kept| std::cmp::Reverse(kept.used));
        // Serial writer runs queued forgets after in-flight saves, so trim synchronously now.
        self.forget_beyond_bounds(policy);
        true
    }

    fn prune(&mut self, policy: &ClipboardHistoryPolicy) -> bool {
        self.measure_budget();
        self.forget_beyond_bounds(policy)
    }

    /// Evicts oldest saved copies beyond `policy.keep` or `self.budget`; when `policy.keep == 0`,
    /// stops keeping new copies while leaving already-saved copies on disk until explicitly
    /// forgotten.
    fn forget_beyond_bounds(&mut self, policy: &ClipboardHistoryPolicy) -> bool {
        let keep = policy.keep as usize;
        if keep == 0 {
            return false;
        }
        let mut held = 0u64;
        let records = &self.records;
        let budget = self.budget;
        let Some(cut) = self.kept.iter().enumerate().position(|(index, kept)| {
            held = held.saturating_add(records.get(&kept.entry.entry).map_or(0, stored_bytes));
            index >= keep || budget.is_some_and(|budget| held > budget)
        }) else {
            return false;
        };
        let entries = self
            .kept
            .split_off(cut)
            .into_iter()
            .map(|kept| kept.entry.entry)
            .collect::<Vec<_>>();
        for entry in &entries {
            self.records.remove(entry);
        }
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(ClipboardHistoryJob::Forget { entries });
        }
        true
    }
}

/// Whether every form of a copy is empty: what a program that clears the
/// clipboard by copying nothing leaves.
fn clipboard_contents_empty(contents: &BTreeMap<String, Arc<ClipboardPayload>>) -> bool {
    contents.values().all(|payload| payload.len() == 0)
}

/// Checks byte equality across all forms so duplicate copies replace rather than duplicate entries;
/// only in-memory copies match, because disk-spilled copies count as different to avoid event-loop
/// disk reads.
fn same_clipboard_contents(
    left: &BTreeMap<String, Arc<ClipboardPayload>>,
    right: &BTreeMap<String, Arc<ClipboardPayload>>,
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|((left_mime, left), (right_mime, right))| {
                left_mime == right_mime
                    && match (left.as_ref(), right.as_ref()) {
                        (ClipboardPayload::Memory(left, _), ClipboardPayload::Memory(right, _)) => {
                            left == right
                        }
                        _ => Arc::ptr_eq(left, right),
                    }
            })
}

/// Reads up to `bound` bytes from `payload`; safe on the event loop because kept forms live in
/// memory or an already-written private spool file and never wait on another program.
fn clipboard_payload_prefix(payload: &ClipboardPayload, bound: usize) -> Vec<u8> {
    let length = usize::try_from(payload.len().min(bound as u64)).unwrap_or(bound);
    let mut bytes = vec![0; length];
    let mut offset = 0;
    while offset < length {
        match payload.read_at(offset as u64, &mut bytes[offset..]) {
            Ok(0) | Err(_) => break,
            Ok(read) => offset += read,
        }
    }
    bytes.truncate(offset);
    bytes
}

fn bounded_text(bytes: &[u8], bound: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut end = text.len().min(bound);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn picture_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((width, height));
    }
    if bytes.len() >= 26 && bytes.starts_with(b"BM") {
        let width = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
        let height = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
        return Some((width.unsigned_abs(), height.unsigned_abs()));
    }
    None
}

fn describe_clipboard_contents(
    entry: u64,
    copied_at: u64,
    source: ClipboardHistorySource,
    contents: &BTreeMap<String, Arc<ClipboardPayload>>,
) -> ClipboardHistoryEntry {
    let text = [
        "text/plain;charset=utf-8",
        "text/plain;charset=UTF-8",
        "UTF8_STRING",
        "text/plain",
    ]
    .into_iter()
    .find_map(|mime| contents.get(mime));
    let files = ["text/uri-list", "x-special/gnome-copied-files"]
        .into_iter()
        .find_map(|mime| contents.get(mime));
    let picture = ["image/png", "image/bmp", "image/jpeg", "image/svg+xml"]
        .into_iter()
        .find_map(|mime| contents.get(mime));
    let (kind, preview, size) = if let Some(files) = files {
        let bytes = clipboard_payload_prefix(files, MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES);
        (
            ClipboardHistoryKind::Files,
            bounded_text(&bytes, MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES),
            None,
        )
    } else if let Some(text) = text.filter(|text| text.len() > 0 || picture.is_none()) {
        let bytes = clipboard_payload_prefix(text, MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES);
        (
            ClipboardHistoryKind::Text,
            bounded_text(&bytes, MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES),
            None,
        )
    } else {
        let size = picture.and_then(|picture| picture_size(&clipboard_payload_prefix(picture, 32)));
        (ClipboardHistoryKind::Picture, String::new(), size)
    };
    let mut distinct: Vec<*const ClipboardPayload> = Vec::new();
    let mut bytes = 0u64;
    for payload in contents.values() {
        if !distinct.contains(&Arc::as_ptr(payload)) {
            distinct.push(Arc::as_ptr(payload));
            bytes = bytes.saturating_add(payload.len());
        }
    }
    ClipboardHistoryEntry {
        entry,
        copied_at,
        kind,
        preview,
        size,
        bytes,
        source,
        saved: false,
    }
}

fn history_identity(identity: String) -> Option<String> {
    let identity = identity.trim();
    (!identity.is_empty()
        && identity.len() <= MAX_CLIPBOARD_HISTORY_IDENTITY_LENGTH
        && !identity.chars().any(char::is_control))
    .then(|| identity.to_owned())
}

impl WaylandState {
    fn clipboard_history_locked(&self) -> bool {
        self.desktop_appearance.lock_screen || self.desktop_power.lock_required
    }

    fn clipboard_history_changed(&mut self) {
        self.pending_client_events
            .push(DesktopEvent::ClipboardHistoryChanged);
    }

    /// The program a Wayland client's copy is from, or nothing when its copy
    /// may not be kept: history off, the session locked, a password field
    /// focused in that program, or a program the policy excludes.
    pub(super) fn clipboard_history_source_for_client(
        &self,
        client: Option<&Client>,
    ) -> Option<ClipboardHistorySource> {
        if !self
            .clipboard_history
            .records_anything(self.desktop.clipboard_history_policy())
            || self.clipboard_history_locked()
        {
            return None;
        }
        if let Some((field, hint, purpose)) = self.seat.text_input().active_content_type() {
            let same_client = client.is_some_and(|client| {
                self.display_handle
                    .get_client(field.id())
                    .is_ok_and(|owner| owner == *client)
            });
            let secret = hint.intersects(ContentHint::SensitiveData | ContentHint::HiddenText)
                || matches!(purpose, ContentPurpose::Password | ContentPurpose::Pin);
            if same_client && secret {
                info!(
                    event = "clipboard_history_refused",
                    reason = "password_field",
                    "a copy made from a password field is not kept"
                );
                return None;
            }
        }
        let focused = self.focused_window.and_then(|focused| {
            self.windows
                .iter()
                .find(|window| window.id == focused && window.shell.alive())
        });
        let client_app_id = focused
            .filter(|window| {
                client.is_some_and(|client| {
                    window
                        .surface()
                        .and_then(|surface| self.display_handle.get_client(surface.id()).ok())
                        .is_some_and(|owner| owner == *client)
                })
            })
            .and_then(|window| history_identity(window.shell.client_app_id()));
        let source = ClipboardHistorySource {
            application_id: client
                .and_then(|client| self.transfer_principal(client))
                .and_then(|(id, _)| history_identity(id)),
            client_app_id,
        };
        self.clipboard_history_admits(source)
    }

    pub(super) fn clipboard_history_source_for_x11(
        &self,
        xwm: XwmId,
    ) -> Option<ClipboardHistorySource> {
        if !self
            .clipboard_history
            .records_anything(self.desktop.clipboard_history_policy())
            || self.clipboard_history_locked()
        {
            return None;
        }
        let client_app_id = self
            .focused_window
            .and_then(|focused| {
                self.windows.iter().find(|window| {
                    window.id == focused
                        && window.shell.alive()
                        && window.shell.xwm_id() == Some(xwm)
                })
            })
            .and_then(|window| history_identity(window.shell.client_app_id()));
        let source = ClipboardHistorySource {
            application_id: self
                .xwayland_launch_identity(xwm)
                .and_then(|(_, id)| history_identity(id)),
            client_app_id,
        };
        self.clipboard_history_admits(source)
    }

    fn clipboard_history_admits(
        &self,
        source: ClipboardHistorySource,
    ) -> Option<ClipboardHistorySource> {
        if self.desktop.clipboard_history_policy().excludes(&source) {
            info!(
                event = "clipboard_history_refused",
                reason = "excluded_program",
                "a copy from a program the history never remembers is not kept"
            );
            return None;
        }
        Some(source)
    }

    pub(super) fn clipboard_history_candidate(&mut self, source: Option<ClipboardHistorySource>) {
        self.clipboard_history.candidate = source.map(|source| (self.clipboard_revision, source));
    }

    /// The clipboard was replaced, or its owner cleared it. Call after the
    /// clipboard revision has advanced for the new selection.
    pub(super) fn clipboard_history_replaced(&mut self, cleared: bool) {
        let mut changed = false;
        // A copy still waiting on its replacement was replaced again before
        // that replacement settled: it was real, and it is kept.
        if let Some((_, held)) = self.clipboard_history.superseded.take() {
            let policy = self.desktop.clipboard_history_policy();
            changed |= self.clipboard_history.commit(policy, held);
        }
        self.clipboard_history.candidate = None;
        if let Some(held) = self.clipboard_history.current.take() {
            changed = true;
            if !cleared {
                self.clipboard_history.superseded = Some((self.clipboard_revision, held));
            }
        }
        if changed {
            self.clipboard_history_changed();
        }
    }

    /// The replacement at `revision` settled as `replacement`. The copy it
    /// replaced is kept unless the replacement is empty — a program clearing
    /// the clipboard by copying nothing — or the very same copy again.
    fn clipboard_history_replacement_settled(
        &mut self,
        revision: u64,
        replacement: &BTreeMap<String, Arc<ClipboardPayload>>,
    ) -> bool {
        let real = !clipboard_contents_empty(replacement)
            && !self
                .clipboard_history
                .superseded
                .as_ref()
                .is_some_and(|(_, held)| same_clipboard_contents(&held.contents, replacement));
        self.clipboard_history_settled(revision, real)
    }

    /// The replacement at `revision` settled: `real` when the copy it
    /// replaced is to be kept.
    fn clipboard_history_settled(&mut self, revision: u64, real: bool) -> bool {
        let Some((awaited, _)) = &self.clipboard_history.superseded else {
            return false;
        };
        if *awaited != revision {
            return false;
        }
        let (_, held) = self
            .clipboard_history
            .superseded
            .take()
            .expect("a superseded copy");
        if real {
            let policy = self.desktop.clipboard_history_policy();
            self.clipboard_history.commit(policy, held);
        }
        true
    }

    pub(super) fn clipboard_history_captured(
        &mut self,
        revision: u64,
        contents: &ClipboardHistoryContents,
    ) {
        let real = !clipboard_contents_empty(contents);
        let mut changed = self.clipboard_history_replacement_settled(revision, contents);
        if let Some((_, source)) = self
            .clipboard_history
            .candidate
            .take_if(|(candidate, _)| *candidate == revision)
        {
            if real {
                self.clipboard_history_hold(source, Arc::clone(contents));
                changed = true;
            }
        }
        if changed {
            self.clipboard_history_changed();
        }
    }

    /// A client copy at `revision` will not be read: it was marked secret,
    /// offered nothing the backup reads, or could not be read. Whatever it
    /// replaced was a real copy and is kept.
    pub(super) fn clipboard_history_uncaptured(&mut self, revision: u64) {
        if self
            .clipboard_history
            .candidate
            .as_ref()
            .is_some_and(|(candidate, _)| *candidate == revision)
        {
            self.clipboard_history.candidate = None;
        }
        if self.clipboard_history_settled(revision, true) {
            self.clipboard_history_changed();
        }
    }

    /// A copy the generation composed itself, already installed at the
    /// current revision.
    pub(super) fn clipboard_history_composed(
        &mut self,
        remember: bool,
        contents: &ClipboardHistoryContents,
    ) {
        let revision = self.clipboard_revision;
        let real = !clipboard_contents_empty(contents);
        let mut changed = self.clipboard_history_replacement_settled(revision, contents);
        if remember
            && real
            && self
                .clipboard_history
                .records_anything(self.desktop.clipboard_history_policy())
            && !self.clipboard_history_locked()
        {
            self.clipboard_history_hold(ClipboardHistorySource::default(), Arc::clone(contents));
            changed = true;
        }
        if changed {
            self.clipboard_history_changed();
        }
    }

    fn clipboard_history_hold(
        &mut self,
        source: ClipboardHistorySource,
        contents: ClipboardHistoryContents,
    ) {
        let entry = self.clipboard_history.allocate_entry();
        let described = describe_clipboard_contents(
            entry,
            crate::clock::wall_since_epoch().as_secs(),
            source,
            &contents,
        );
        self.clipboard_history.current = Some(Held {
            entry: described,
            used: crate::clock::wall_unix_millis(),
            contents,
        });
    }

    pub(super) fn configure_clipboard_history(&mut self, policy: ClipboardHistoryPolicy) {
        if *self.desktop.clipboard_history_policy() == policy {
            return;
        }
        let mut changed = false;
        if policy.keep == 0 {
            // Nothing new is kept: the copies only held in memory go, and the
            // ones already on disk stay until they are forgotten.
            changed |= self.clipboard_history.current.take().is_some();
            changed |= self.clipboard_history.superseded.take().is_some();
            self.clipboard_history.candidate = None;
        }
        changed |= self.clipboard_history.prune(&policy);
        self.desktop.configure_clipboard_history(policy);
        if changed {
            self.clipboard_history_changed();
        }
    }

    pub(super) fn forget_clipboard_history(&mut self, forget: ClipboardHistoryForget) {
        let history = &mut self.clipboard_history;
        let forgotten = |entry: u64| match &forget {
            ClipboardHistoryForget::All => true,
            ClipboardHistoryForget::Entries { entries } => entries.contains(&entry),
        };
        let mut changed = false;
        if history
            .current
            .as_ref()
            .is_some_and(|held| forgotten(held.entry.entry))
        {
            history.current = None;
            changed = true;
        }
        if history
            .superseded
            .as_ref()
            .is_some_and(|(_, held)| forgotten(held.entry.entry))
        {
            history.superseded = None;
            changed = true;
        }
        let entries = history
            .kept
            .iter()
            .map(|kept| kept.entry.entry)
            .filter(|entry| forgotten(*entry))
            .collect::<Vec<_>>();
        if !entries.is_empty() {
            history
                .kept
                .retain(|kept| !entries.contains(&kept.entry.entry));
            for entry in &entries {
                history.records.remove(entry);
            }
            changed = true;
        }
        if let Some(jobs) = &history.jobs {
            let job = match forget {
                ClipboardHistoryForget::All => Some(ClipboardHistoryJob::ForgetAll),
                ClipboardHistoryForget::Entries { .. } if !entries.is_empty() => {
                    Some(ClipboardHistoryJob::Forget { entries })
                }
                ClipboardHistoryForget::Entries { .. } => None,
            };
            if let Some(job) = job {
                let _ = jobs.send(job);
            }
        }
        if changed {
            self.clipboard_history_changed();
        }
    }

    /// Puts one kept copy back on the clipboard and moves it to the top.
    pub(super) fn restore_clipboard_history(&mut self, entry: u64) {
        if self
            .clipboard_history
            .current
            .as_ref()
            .is_some_and(|held| held.entry.entry == entry)
        {
            return;
        }
        let contents = if let Some((_, held)) = self
            .clipboard_history
            .superseded
            .as_ref()
            .filter(|(_, held)| held.entry.entry == entry)
        {
            Ok(Arc::clone(&held.contents))
        } else {
            match (
                &self.clipboard_history.directory,
                self.clipboard_history.records.get(&entry),
            ) {
                (Some(directory), Some(record)) => open_kept_copy(directory, record),
                _ => return,
            }
        };
        let contents = match contents {
            Ok(contents) => contents,
            Err(error) => {
                warn!(
                    event = "clipboard_history_restore_failed",
                    error = %format_args!("{error:#}"),
                    "the clipboard is left as it was"
                );
                self.pending_client_events
                    .push(DesktopEvent::ClipboardHistoryFailed {
                        reason: ClipboardHistoryFailureKind::RestoreFailed,
                    });
                return;
            }
        };
        let mime_types = contents.keys().cloned().collect::<Vec<_>>();
        self.invalidate_clipboard_capture();
        let offered = self.offered_clipboard_mime_types(&mime_types);
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            offered.clone(),
            ClipboardSelection::Composed(Arc::clone(&contents)),
        );
        self.hold_clipboard(Some(offered), None);
        self.clipboard_history_replaced(false);
        // The copy just replaced settles at once: this replacement is real.
        self.clipboard_history_settled(self.clipboard_revision, true);
        let used = crate::clock::wall_unix_millis();
        if let Some(position) = self
            .clipboard_history
            .kept
            .iter()
            .position(|kept| kept.entry.entry == entry)
        {
            let mut kept = self.clipboard_history.kept.remove(position);
            kept.used = used;
            self.clipboard_history.kept.insert(0, kept);
            if let Some(record) = self.clipboard_history.records.get_mut(&entry) {
                record.used = used;
                if let Some(jobs) = &self.clipboard_history.jobs {
                    let _ = jobs.send(ClipboardHistoryJob::Touch {
                        record: record.clone(),
                    });
                }
            }
        }
        info!(
            event = "clipboard_history_restored",
            mime_types = mime_types.len(),
            "a kept copy is on the clipboard again"
        );
        self.clipboard_history_changed();
    }
}

impl Runtime {
    pub(super) fn finish_clipboard_history_work(&mut self, outcome: ClipboardHistoryOutcome) {
        let failure = match outcome {
            ClipboardHistoryOutcome::Saved { entry, result } => match result {
                Ok(()) => {
                    let history = &mut self.wayland.clipboard_history;
                    if let Some(kept) = history
                        .kept
                        .iter_mut()
                        .find(|kept| kept.entry.entry == entry)
                    {
                        kept.entry.saved = true;
                    }
                    if let Some(record) = history.records.get_mut(&entry) {
                        record.entry.saved = true;
                    }
                    self.wayland.clipboard_history_changed();
                    None
                }
                Err(error) => {
                    warn!(
                        event = "clipboard_history_save_failed",
                        error = %format_args!("{error:#}"),
                        "the copy is not kept"
                    );
                    let history = &mut self.wayland.clipboard_history;
                    history.kept.retain(|kept| kept.entry.entry != entry);
                    history.records.remove(&entry);
                    self.wayland.clipboard_history_changed();
                    Some(ClipboardHistoryFailureKind::SaveFailed)
                }
            },
            ClipboardHistoryOutcome::Forgotten { result } => result.err().map(|error| {
                warn!(
                    event = "clipboard_history_forget_failed",
                    error = %format_args!("{error:#}")
                );
                ClipboardHistoryFailureKind::ForgetFailed
            }),
            ClipboardHistoryOutcome::Touched { entry, result } => {
                if let Err(error) = result {
                    // The copy is kept; only its place after a restart is
                    // older than it is now.
                    warn!(
                        event = "clipboard_history_touch_failed",
                        entry,
                        error = %format_args!("{error:#}")
                    );
                }
                None
            }
        };
        if let Some(reason) = failure {
            self.wayland
                .pending_client_events
                .push(DesktopEvent::ClipboardHistoryFailed { reason });
        }
        self.forward_client_events();
    }
}

fn entry_directory_name(entry: u64) -> String {
    format!("{entry:016x}")
}

/// Creates the history's private directory, refusing one another account or
/// a wider mode could read.
fn private_history_directory(directory: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(directory)?;
    // SAFETY: geteuid has no preconditions.
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the clipboard history directory is not private to this account",
        ));
    }
    Ok(())
}

/// Reads back every complete kept copy, and removes the half-written and
/// half-forgotten leftovers an interrupted writer leaves behind.
fn load_clipboard_history(directory: &Path) -> Result<Vec<StoredRecord>> {
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("list the clipboard history"),
    };
    private_history_directory(directory).context("check the clipboard history is private")?;
    let mut records = Vec::new();
    for item in listing {
        let item = item.context("list the clipboard history")?;
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            if name.ends_with(".partial") || name.ends_with(".forgotten") {
                let _ = fs::remove_dir_all(item.path());
            }
            continue;
        }
        let Ok(entry) = u64::from_str_radix(name, 16) else {
            continue;
        };
        match read_kept_record(&item.path(), entry) {
            Ok(record) => records.push(record),
            // An unreadable copy is left as it is on disk rather than
            // deleted: it is not shown, and nothing overwrites it.
            Err(error) => warn!(
                event = "clipboard_history_entry_unreadable",
                entry,
                error = %format_args!("{error:#}")
            ),
        }
    }
    Ok(records)
}

fn read_kept_record(path: &Path, entry: u64) -> Result<StoredRecord> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path.join(CLIPBOARD_HISTORY_RECORD))
        .context("open the kept copy's record")?
        .take(MAX_CLIPBOARD_HISTORY_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("read the kept copy's record")?;
    ensure!(
        bytes.len() as u64 <= MAX_CLIPBOARD_HISTORY_RECORD_BYTES,
        "the kept copy's record is larger than this desktop writes"
    );
    let mut record: StoredRecord =
        serde_json::from_slice(&bytes).context("decode the kept copy's record")?;
    ensure!(
        record.version == CLIPBOARD_HISTORY_RECORD_VERSION,
        "the kept copy was written by a newer desktop"
    );
    ensure!(
        record.entry.entry == entry,
        "the kept copy's record names another copy"
    );
    crate::desktop_protocol::validate_clipboard_history(std::slice::from_ref(&record.entry))?;
    ensure!(!record.forms.is_empty(), "the kept copy has no forms");
    for form in &record.forms {
        ensure!(
            !form.mime_types.is_empty()
                && form.file.starts_with("form-")
                && !form.file.contains('/'),
            "the kept copy names a form it cannot have"
        );
    }
    record.entry.saved = true;
    Ok(record)
}

/// Opens every form of one kept copy for pasting. The files are read only by
/// paste writers, positionally, so one open copy serves every paste.
fn open_kept_copy(directory: &Path, record: &StoredRecord) -> Result<ClipboardHistoryContents> {
    let folder = directory.join(entry_directory_name(record.entry.entry));
    let mut contents = BTreeMap::new();
    for form in &record.forms {
        let file = fs::File::open(folder.join(&form.file)).context("open a kept form")?;
        let length = file.metadata().context("measure a kept form")?.len();
        ensure!(
            length == form.length,
            "a kept form is not the length it was written at"
        );
        let payload = Arc::new(ClipboardPayload::kept_file(file, length));
        for mime_type in &form.mime_types {
            contents.insert(mime_type.clone(), Arc::clone(&payload));
        }
    }
    Ok(Arc::new(contents))
}

fn run_clipboard_history_writer(
    directory: &Path,
    measure: &MeasureHistoryFilesystem,
    jobs: &mpsc::Receiver<ClipboardHistoryJob>,
    outcomes: &channel::Sender<ClipboardHistoryOutcome>,
) {
    while let Ok(job) = jobs.recv() {
        let outcome = match job {
            ClipboardHistoryJob::Save { record, contents } => ClipboardHistoryOutcome::Saved {
                entry: record.entry.entry,
                result: save_kept_copy(directory, measure, &record, &contents),
            },
            ClipboardHistoryJob::Touch { record } => ClipboardHistoryOutcome::Touched {
                entry: record.entry.entry,
                result: write_kept_record(
                    &directory.join(entry_directory_name(record.entry.entry)),
                    &record,
                ),
            },
            ClipboardHistoryJob::Forget { entries } => ClipboardHistoryOutcome::Forgotten {
                result: entries.into_iter().try_for_each(|entry| {
                    forget_kept_copy(directory, &entry_directory_name(entry))
                }),
            },
            ClipboardHistoryJob::ForgetAll => ClipboardHistoryOutcome::Forgotten {
                result: forget_every_kept_copy(directory),
            },
        };
        if outcomes.send(outcome).is_err() {
            return;
        }
    }
}

fn private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn write_kept_record(folder: &Path, record: &StoredRecord) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut stored = record.clone();
    stored.entry.saved = false;
    let bytes = serde_json::to_vec(&stored).context("encode the kept copy's record")?;
    let mut replacing =
        seeddesk_atomic_file::Replacing::create(folder.join(CLIPBOARD_HISTORY_RECORD))
            .context("stage the kept copy's record")?;
    replacing
        .file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .context("make the kept copy's record private")?;
    replacing
        .write_all(&bytes)
        .context("write the kept copy's record")?;
    replacing
        .commit_synced_with_permissions(fs::Permissions::from_mode(0o600))
        .context("publish the kept copy's record")
}

fn save_kept_copy(
    directory: &Path,
    measure: &MeasureHistoryFilesystem,
    record: &StoredRecord,
    contents: &BTreeMap<String, Arc<ClipboardPayload>>,
) -> Result<()> {
    private_history_directory(directory).context("prepare the clipboard history")?;
    let name = entry_directory_name(record.entry.entry);
    let partial = directory.join(format!(".{name}.partial"));
    let _ = fs::remove_dir_all(&partial);
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&partial)
            .context("make room for the kept copy")?;
    }
    let written = (|| -> Result<()> {
        let folder = fs::File::open(&partial).context("open the kept copy's room")?;
        let mut chunk = vec![0; 64 * 1024];
        for form in &record.forms {
            let payload = form
                .mime_types
                .first()
                .and_then(|mime| contents.get(mime))
                .context("a kept form has no bytes")?;
            let filesystem = measure(&folder).context("measure the free disk space")?;
            require_history_room(filesystem, payload.len())
                .context("keep the free disk space the account needs")?;
            let mut file = private_file(&partial.join(&form.file)).context("create a kept form")?;
            let mut offset = 0u64;
            while offset < payload.len() {
                let read = match payload.read_at(offset, &mut chunk) {
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error).context("read the copy being kept"),
                };
                ensure!(read != 0, "the copy being kept ended early");
                file.write_all(&chunk[..read])
                    .context("write a kept form")?;
                offset += read as u64;
            }
            file.sync_all().context("settle a kept form")?;
        }
        write_kept_record(&partial, record)?;
        seeddesk_atomic_file::sync_directory(&partial).context("settle the kept copy")?;
        fs::rename(&partial, directory.join(&name)).context("publish the kept copy")?;
        seeddesk_atomic_file::sync_directory(directory).context("settle the clipboard history")
    })();
    if written.is_err() {
        let _ = fs::remove_dir_all(&partial);
    }
    written
}

/// Removes one kept copy: renamed out of sight first, so a copy is never
/// shown half removed after an interruption.
fn forget_kept_copy(directory: &Path, name: &str) -> Result<()> {
    let folder = directory.join(name);
    let forgotten = directory.join(format!(".{name}.forgotten"));
    match fs::rename(&folder, &forgotten) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("set the kept copy aside"),
    }
    fs::remove_dir_all(&forgotten).context("remove the kept copy")
}

fn forget_every_kept_copy(directory: &Path) -> Result<()> {
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("list the clipboard history"),
    };
    let mut result = Ok(());
    for item in listing {
        let item = item.context("list the clipboard history")?;
        let Some(name) = item.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let outcome = if name.starts_with('.') {
            fs::remove_dir_all(item.path()).context("remove a leftover kept copy")
        } else {
            forget_kept_copy(directory, &name)
        };
        if result.is_ok() {
            result = outcome;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const GIB: u64 = 1 << 30;

    fn roomy() -> MeasureHistoryFilesystem {
        answering(1 << 40, 1 << 40)
    }

    fn answering(size: u64, available: u64) -> MeasureHistoryFilesystem {
        Arc::new(move |_: &fs::File| Ok(HistoryFilesystem { size, available }))
    }

    fn text_copy(words: &[u8]) -> ClipboardHistoryContents {
        Arc::new(BTreeMap::from([(
            "text/plain".to_owned(),
            Arc::new(ClipboardPayload::from(words.to_vec())),
        )]))
    }

    fn text_record(entry: u64, words: &[u8]) -> (StoredRecord, ClipboardHistoryContents) {
        let contents = text_copy(words);
        let record = StoredRecord {
            version: CLIPBOARD_HISTORY_RECORD_VERSION,
            entry: describe_clipboard_contents(
                entry,
                1,
                ClipboardHistorySource::default(),
                &contents,
            ),
            used: 1,
            forms: vec![StoredForm {
                mime_types: vec!["text/plain".to_owned()],
                file: "form-0".to_owned(),
                length: words.len() as u64,
            }],
        };
        (record, contents)
    }

    fn history_on(
        directory: &Path,
        size: Arc<AtomicU64>,
    ) -> (ClipboardHistory, mpsc::Receiver<ClipboardHistoryJob>) {
        let (jobs, received) = mpsc::channel();
        let measure: MeasureHistoryFilesystem = Arc::new(move |_: &fs::File| {
            let size = size.load(Ordering::SeqCst);
            Ok(HistoryFilesystem {
                size,
                available: size,
            })
        });
        let history = ClipboardHistory {
            directory: Some(directory.to_owned()),
            jobs: Some(jobs),
            measure,
            ..ClipboardHistory::default()
        };
        (history, received)
    }

    fn copy(history: &mut ClipboardHistory, policy: &ClipboardHistoryPolicy, bytes: usize) -> u64 {
        let entry = history.allocate_entry();
        let contents = text_copy(&vec![b'x'; bytes]);
        let held = Held {
            entry: describe_clipboard_contents(
                entry,
                entry,
                ClipboardHistorySource::default(),
                &contents,
            ),
            used: entry,
            contents,
        };
        history.commit(policy, held);
        entry
    }

    fn kept_entries(history: &ClipboardHistory) -> Vec<u64> {
        history.kept.iter().map(|kept| kept.entry.entry).collect()
    }

    fn forgotten(jobs: &mpsc::Receiver<ClipboardHistoryJob>) -> Vec<u64> {
        jobs.try_iter()
            .filter_map(|job| match job {
                ClipboardHistoryJob::Forget { entries } => Some(entries),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn saved(jobs: &mpsc::Receiver<ClipboardHistoryJob>) -> Vec<u64> {
        jobs.try_iter()
            .filter_map(|job| match job {
                ClipboardHistoryJob::Save { record, .. } => Some(record.entry.entry),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_free_space_floor_is_a_fiftieth_of_the_disk_and_at_least_one_gibibyte() {
        let small = HistoryFilesystem {
            size: 10 * GIB,
            available: 10 * GIB,
        };
        assert_eq!(small.floor(), GIB);
        let large = HistoryFilesystem {
            size: 1000 * GIB,
            available: 1000 * GIB,
        };
        assert_eq!(large.floor(), 20 * GIB);
        assert_eq!(large.budget(), 10 * GIB);
    }

    #[test]
    fn a_copy_that_would_leave_too_little_free_space_is_not_written() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("clipboard-history");
        let (record, contents) = text_record(3, b"kept words");
        let length = 10;
        let floor = HistoryFilesystem {
            size: 100 * GIB,
            available: 0,
        }
        .floor();

        let error = save_kept_copy(
            &directory,
            &answering(100 * GIB, floor + length - 1),
            &record,
            &contents,
        )
        .unwrap_err();
        let cause = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<io::Error>())
            .expect("an input/output error");
        assert_eq!(cause.kind(), io::ErrorKind::StorageFull);
        assert!(
            load_clipboard_history(&directory).unwrap().is_empty(),
            "nothing of the refused copy is kept"
        );
        assert_eq!(
            fs::read_dir(&directory).unwrap().count(),
            0,
            "the refused copy leaves no partial directory behind"
        );

        save_kept_copy(
            &directory,
            &answering(100 * GIB, floor + length),
            &record,
            &contents,
        )
        .unwrap();
        assert_eq!(load_clipboard_history(&directory).unwrap().len(), 1);
    }

    #[test]
    fn kept_copies_stay_within_a_hundredth_of_the_disk_oldest_forgotten_first() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let size = Arc::new(AtomicU64::new(10_000));
        let (mut history, jobs) = history_on(root.path(), Arc::clone(&size));
        let policy = ClipboardHistoryPolicy {
            keep: 10,
            never_remember: Vec::new(),
        };

        let first = copy(&mut history, &policy, 40);
        let second = copy(&mut history, &policy, 40);
        assert_eq!(kept_entries(&history), [second, first]);
        assert!(forgotten(&jobs).is_empty());

        // 120 bytes would pass the budget of 100: the oldest goes.
        let third = copy(&mut history, &policy, 40);
        assert_eq!(kept_entries(&history), [third, second]);
        assert_eq!(forgotten(&jobs), [first]);
        assert!(!history.records.contains_key(&first));

        // The budget follows the disk, measured again on each prune.
        size.store(5_000, Ordering::SeqCst);
        assert!(history.prune(&policy));
        assert_eq!(kept_entries(&history), [third]);
        assert_eq!(forgotten(&jobs), [second]);

        size.store(10_000, Ordering::SeqCst);
        let fewer = ClipboardHistoryPolicy {
            keep: 2,
            never_remember: Vec::new(),
        };
        let fourth = copy(&mut history, &fewer, 1);
        let fifth = copy(&mut history, &fewer, 1);
        assert_eq!(kept_entries(&history), [fifth, fourth]);
        assert_eq!(forgotten(&jobs), [third]);
    }

    #[test]
    fn a_copy_larger_than_the_whole_history_is_not_written() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let (mut history, jobs) = history_on(root.path(), Arc::new(AtomicU64::new(10_000)));
        let policy = ClipboardHistoryPolicy {
            keep: 10,
            never_remember: Vec::new(),
        };
        let small = copy(&mut history, &policy, 30);
        assert_eq!(saved(&jobs), [small]);

        let entry = history.allocate_entry();
        let contents = text_copy(&[b'x'; 101]);
        let large = Held {
            entry: describe_clipboard_contents(
                entry,
                entry,
                ClipboardHistorySource::default(),
                &contents,
            ),
            used: entry,
            contents,
        };
        assert!(!history.commit(&policy, large));
        assert!(saved(&jobs).is_empty(), "the large copy is never written");
        assert_eq!(
            kept_entries(&history),
            [small],
            "the copies already kept stay"
        );
        assert!(!history.records.contains_key(&entry));
    }

    #[test]
    fn picture_sizes_come_from_png_and_bmp_headers() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(1920u32.to_be_bytes());
        png.extend(1080u32.to_be_bytes());
        assert_eq!(picture_size(&png), Some((1920, 1080)));
        let mut bmp = vec![b'B', b'M'];
        bmp.resize(18, 0);
        bmp.extend(640i32.to_le_bytes());
        bmp.extend((-480i32).to_le_bytes());
        assert_eq!(picture_size(&bmp), Some((640, 480)));
        assert_eq!(picture_size(b"GIF89a"), None);
    }

    #[test]
    fn previews_stop_on_a_character_boundary() {
        let text = "é".repeat(MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES);
        let preview = bounded_text(text.as_bytes(), MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES);
        assert!(preview.len() <= MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES);
        assert!(preview.chars().all(|letter| letter == 'é'));
    }

    #[test]
    fn a_kept_copy_is_written_whole_read_back_and_forgotten() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("clipboard-history");
        let text = Arc::new(ClipboardPayload::from(b"kept words".to_vec()));
        let contents = BTreeMap::from([
            ("text/plain".to_owned(), Arc::clone(&text)),
            ("text/plain;charset=utf-8".to_owned(), text),
        ]);
        let entry = describe_clipboard_contents(7, 1, ClipboardHistorySource::default(), &contents);
        assert_eq!(entry.kind, ClipboardHistoryKind::Text);
        assert_eq!(entry.preview, "kept words");
        assert_eq!(entry.bytes, 10, "a form under two names is counted once");
        let record = StoredRecord {
            version: CLIPBOARD_HISTORY_RECORD_VERSION,
            entry,
            used: 5,
            forms: vec![StoredForm {
                mime_types: vec![
                    "text/plain".to_owned(),
                    "text/plain;charset=utf-8".to_owned(),
                ],
                file: "form-0".to_owned(),
                length: 10,
            }],
        };
        save_kept_copy(&directory, &roomy(), &record, &contents).unwrap();
        let loaded = load_clipboard_history(&directory).unwrap();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].entry.saved);
        let opened = open_kept_copy(&directory, &loaded[0]).unwrap();
        assert_eq!(
            opened["text/plain;charset=utf-8"].prefix(64).unwrap(),
            b"kept words"
        );
        // An interrupted writer's leftovers are cleared, never shown.
        fs::create_dir(directory.join(".0000000000000009.partial")).unwrap();
        assert_eq!(load_clipboard_history(&directory).unwrap().len(), 1);
        assert!(!directory.join(".0000000000000009.partial").exists());
        forget_kept_copy(&directory, &entry_directory_name(7)).unwrap();
        assert!(load_clipboard_history(&directory).unwrap().is_empty());
    }
}
