//! Generation-owned login startup and the startup service Settings' Startup
//! Applications page asks.
use super::background_startup::{
    self, ManagedStartupDecision, ResolvedDefaultRecipe, StartupAttemptEvidence,
    StartupDecisionContext, XdgStartupChoice,
};
use super::*;
use crate::autostart_observation::text::{self, Text};
use crate::{
    autostart_observation::{self, Evidence, Presence},
    program::autostart::{self as entries, StartupEntry},
};
use seeddesk_core::{
    background_portal::{
        ManagedStartupEntry, RegisteredPrincipalId, RegisteredStartupRecipe,
        MAX_BACKGROUND_PREFERENCES,
    },
    desktop_protocol::{
        ApplicationLaunchFailureKind, DesktopTool, DesktopToolOwner, DesktopToolRequest,
        PersistentWriteId,
    },
};
use seeddesk_locale::Language;
use std::sync::mpsc::{self, Receiver};

pub(super) const AUTOSTART_APPLICATION_ID: &str = "desktop-autostart";
/// The service-context key an XDG entry's launch carries its entry ID under,
/// so the launch context the generation then gives it names the entry.
const AUTOSTART_ENTRY_CONTEXT: &str = "autostart_entry";
const PAGE_SIZE: usize = 12;

/// Per-entry desktop-tool consent (window lists, panels/overlays, screen copy). On-disk entries
/// prompt on first use and persist across launches and logins until Stop on a screen-copy indicator
/// revokes screen copy; only entries marked desktop tools skip prompts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct StartupToolChoice {
    /// Marked a desktop tool: started with every tool, asked about none.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) desktop_tool: bool,
    /// The person's answer to each tool the entry asked about; `true` allows.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) answers: BTreeMap<DesktopTool, bool>,
}

impl StartupToolChoice {
    fn is_empty(&self) -> bool {
        !self.desktop_tool && self.answers.is_empty()
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StartupMode {
    #[default]
    Once,
    Separate,
    Disabled,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StartupRow {
    entry: StartupEntry,
    evidence: Evidence,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status_text: Option<Text>,
}
impl StartupRow {
    fn observed(entry: StartupEntry, evidence: Evidence) -> Self {
        Self {
            status: entry
                .reason
                .clone()
                .unwrap_or_else(|| evidence.detail.clone()),
            status_text: if entry.reason.is_some() {
                entry.reason_text.clone()
            } else {
                evidence.detail_text.clone()
            },
            entry,
            evidence,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StartupAttempt {
    command: Vec<String>,
    dbus_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    report: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    managed: Option<ManagedStartupAttempt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedStartupAttempt {
    recipe: RegisteredStartupRecipe,
    token: SurfaceIdentity,
    context: Option<u64>,
    status: ManagedStartupStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ManagedStartupStatus {
    Requested,
    Failed(ApplicationLaunchFailureKind),
}

const BACKGROUND_STARTUP_TOKEN: &str = "background_startup_attempt";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct StartupSession {
    session: String,
    launches: u32,
    scanned: bool,
    // Set on worker recovery (lost login ledger) to block automatic commands while still allowing
    // manual Start.
    automatic_suppressed: bool,
    // Frozen at real session creation; None in migrated state defers all managed starts.
    background_snapshot: Option<Vec<ManagedStartupEntry>>,
    // Readings this session spent waiting for complete startup evidence
    // before the automatic decision below was allowed to act on one.
    incomplete_readings: u32,
    // When the first of them was read, in microseconds of the boot's
    // monotonic behaviour time (`monotonic_micros`): what the patience runs
    // from.
    incomplete_since: Option<u64>,
    rows: Rc<Vec<StartupRow>>,
    attempts: BTreeMap<String, StartupAttempt>,
    pending: VecDeque<String>,
    notice: Option<String>,
    preferences_notice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice_text: Option<Text>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preferences_notice_text: Option<Text>,
    preferences_pending: bool,
    scans: VecDeque<StartupScanRecord>,
    // Partial observations may replace displayed rows but never prove removal.
    // Only an accepted complete catalog reconciles logical entry incarnations.
    catalog_complete: bool,
    entry_identities: BTreeMap<String, StartupEntryIdentity>,
    sets: VecDeque<StartupSetRecord>,
    latest_set: Option<PersistentWriteId>,
    // The XDG entry each launch context this session gave an entry's launch
    // names, so a tool question or a screen copier is known as the entry's.
    entry_launches: BTreeMap<u64, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupEntryIdentity {
    source: PathBuf,
    incarnation: SurfaceIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupEntryRef {
    id: String,
    incarnation: SurfaceIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupSetRef {
    session: String,
    request: PersistentWriteId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StartupSetState {
    Pending,
    Succeeded,
    Failed,
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupSetCompletion {
    reference: StartupSetRef,
    entry: StartupEntryRef,
    mode: StartupMode,
    page: usize,
    state: StartupSetState,
    #[serde(deserialize_with = "Option::deserialize")]
    view: Option<StartupView>,
    #[serde(deserialize_with = "Option::deserialize")]
    error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupSetRecord {
    completion: StartupSetCompletion,
    expected: serde_json::Value,
    // CLOCK_MONOTONIC deadline shared across replacement generations; never refreshed by
    // observations.
    admitted_micros: u64,
    expires_micros: u64,
}

const SET_PATIENCE_MICROS: u64 = 20_000_000;
#[derive(Debug)]
struct ScanResult {
    rows: Option<Vec<StartupRow>>,
    reports: BTreeMap<String, ObservedStartupReport>,
    error: Option<String>,
    error_text: Option<Text>,
    /// Whether `rows` saw every process and bus; if false, the once-per-session automatic decision
    /// retries instead of proving entries absent. Results carrying no catalog report `true` and
    /// decide nothing.
    complete: bool,
}
/// Time budget (15s, not reading count) to retry incomplete startup scans before conservatively
/// starting entries. Early session fork/exec churn hides running processes and stretches under load
/// while wake intervals stay fixed.
const INCOMPLETE_EVIDENCE_PATIENCE: std::time::Duration = std::time::Duration::from_secs(15);
const MAX_STARTUP_RECORDS: usize = 8;
const MAX_STARTUP_RECORD_BYTES: usize =
    seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES - 512;
// Reserve bounded future result envelopes as well as exact pending settings.
// This permits overlapping explicit saves while keeping admission independent
// of whether an earlier writer result has reached the generation yet.
const MAX_STARTUP_RETAINED_BYTES: usize =
    8 * seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupScanRef {
    scope: SurfaceIdentity,
    serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StartupScanKind {
    Reports,
    Catalog,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StartupScanState {
    Pending,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupViewRow {
    id: String,
    name: String,
    mode: StartupMode,
    status: String,
    detail: String,
    eligible: bool,
    command: String,
    path: String,
    incarnation: Option<SurfaceIdentity>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    desktop_tool: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupView {
    rows: Vec<StartupViewRow>,
    page: usize,
    pages: usize,
    busy: bool,
    notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupScanRecord {
    reference: StartupScanRef,
    kind: StartupScanKind,
    page: usize,
    state: StartupScanState,
    #[serde(deserialize_with = "Option::deserialize")]
    view: Option<StartupView>,
    #[serde(deserialize_with = "Option::deserialize")]
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanPurpose {
    Bootstrap,
    Foreground,
}

struct ScanWorker {
    reference: StartupScanRef,
    purpose: ScanPurpose,
    reply: Receiver<ScanResult>,
}

#[derive(Debug)]
struct ObservedStartupReport {
    report: PathBuf,
    status: String,
    status_text: Option<Text>,
}

thread_local! {
    static WORK: RefCell<Option<ScanWorker>> = const { RefCell::new(None) };
    static SCAN_SCOPE: Cell<Option<SurfaceIdentity>> = const { Cell::new(None) };
    static NEXT_SCAN: Cell<u64> = const { Cell::new(0) };
}

fn scan_reply(record: &StartupScanRecord) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({"version":2,"result":"autostart_scan","scan":record}))
        .expect("typed startup scan reply")
}

fn valid_scan_record(record: &StartupScanRecord) -> bool {
    if record.reference.serial == 0 || record.page >= entries::MAX_ENTRIES {
        return false;
    }
    let state_valid = match record.state {
        StartupScanState::Pending => record.view.is_none() && record.error.is_none(),
        StartupScanState::Succeeded => record.view.is_some() && record.error.is_none(),
        StartupScanState::Failed => record.error.as_ref().is_some_and(|error| !error.is_empty()),
    };
    state_valid
        && record
            .error
            .as_ref()
            .is_none_or(|error| error.chars().count() <= 512)
        && record
            .view
            .as_ref()
            .is_none_or(|view| view.page == record.page && valid_startup_view(view))
}

fn valid_startup_view(view: &StartupView) -> bool {
    view.page < entries::MAX_ENTRIES
        && (1..=entries::MAX_ENTRIES.div_ceil(PAGE_SIZE)).contains(&view.pages)
        && view.rows.len() <= PAGE_SIZE
        && view
            .notice
            .as_ref()
            .is_none_or(|notice| notice.len() <= 8192)
        && view.rows.iter().all(|row| {
            !row.id.is_empty()
                && row.id.len() <= 255
                && row.name.chars().count() <= 120
                && row.status.len() <= 4096
                && row.detail.len() <= 4096
                && row.command.chars().count() <= 512
                && row.path.chars().count() <= 512
        })
}

fn scan_record_fits(record: &StartupScanRecord) -> bool {
    valid_scan_record(record)
        && serde_json::to_vec(record).is_ok_and(|bytes| bytes.len() <= MAX_STARTUP_RECORD_BYTES)
        && scan_reply(record).len()
            <= seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
}

fn startup_records_bytes(startup: &StartupSession) -> Option<usize> {
    let mut bytes = 64_usize;
    // Message sidecars live only in generation state. Charge their exact added
    // JSON fields to the existing retained budget, including opaque arguments;
    // they never increase the ledger's capacity or the service reply envelope.
    let field_bytes = |name: &str, source: &Option<Text>| -> Option<usize> {
        match source {
            // None is omitted in serialized generation state.
            None => Some(0),
            Some(source) => serde_json::to_vec(source)
                .ok()?
                .len()
                .checked_add(name.len() + 4),
        }
    };
    bytes = bytes.checked_add(field_bytes("notice_text", &startup.notice_text)?)?;
    bytes = bytes.checked_add(field_bytes(
        "preferences_notice_text",
        &startup.preferences_notice_text,
    )?)?;
    for row in startup.rows.iter() {
        bytes = bytes.checked_add(field_bytes("status_text", &row.status_text)?)?;
        bytes = bytes.checked_add(field_bytes("detail_text", &row.evidence.detail_text)?)?;
        bytes = bytes.checked_add(field_bytes("reason_text", &row.entry.reason_text)?)?;
    }
    for scan in &startup.scans {
        let size = if scan.state == StartupScanState::Pending {
            MAX_STARTUP_RECORD_BYTES
        } else {
            serde_json::to_vec(scan).ok()?.len()
        };
        bytes = bytes.checked_add(size)?;
    }
    for set in &startup.sets {
        let size = serde_json::to_vec(set).ok()?.len();
        let size = if set.completion.state == StartupSetState::Pending {
            size.checked_sub(serde_json::to_vec(&set.completion).ok()?.len())?
                .checked_add(MAX_STARTUP_RECORD_BYTES)?
        } else {
            size
        };
        bytes = bytes.checked_add(size)?;
    }
    Some(bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartupRecordRef {
    Scan(StartupScanRef),
    Save(PersistentWriteId),
}

fn trim_startup_records(startup: &mut StartupSession, protected: StartupRecordRef) -> bool {
    loop {
        let terminal = startup
            .scans
            .iter()
            .filter(|record| record.state != StartupScanState::Pending)
            .count()
            + startup
                .sets
                .iter()
                .filter(|record| record.completion.state != StartupSetState::Pending)
                .count();
        if startup.scans.len() + startup.sets.len() <= MAX_STARTUP_RECORDS + 1
            && terminal <= MAX_STARTUP_RECORDS
            && startup_records_bytes(startup)
                .is_some_and(|bytes| bytes <= MAX_STARTUP_RETAINED_BYTES)
        {
            return true;
        }
        // Evict only terminal records except `protected`, keeping FIFO order among terminal records
        // per family. Pure insertion-order eviction would drop an admitted producer's reserved
        // future result or a delayed completion immediately.
        if let Some(index) = startup.scans.iter().position(|record| {
            record.state != StartupScanState::Pending
                && protected != StartupRecordRef::Scan(record.reference)
        }) {
            startup.scans.remove(index);
        } else if let Some(index) = startup.sets.iter().position(|record| {
            record.completion.state != StartupSetState::Pending
                && protected != StartupRecordRef::Save(record.completion.reference.request)
        }) {
            startup.sets.remove(index);
        } else {
            return false;
        }
    }
}

fn retain_scan(startup: &mut StartupSession, record: StartupScanRecord) -> bool {
    if !scan_record_fits(&record)
        || (record.state == StartupScanState::Pending
            && startup.scans.iter().any(|old| {
                old.state == StartupScanState::Pending && old.reference != record.reference
            }))
    {
        return false;
    }
    let protected = StartupRecordRef::Scan(record.reference);
    if let Some(index) = startup
        .scans
        .iter()
        .position(|old| old.reference == record.reference)
    {
        startup.scans[index] = record;
    } else {
        startup.scans.push_back(record);
    }
    trim_startup_records(startup, protected)
}

fn scan_failed(
    mut record: StartupScanRecord,
    reason: Text,
    language: Language,
) -> StartupScanRecord {
    record.state = StartupScanState::Failed;
    record.view = None;
    record.error = Some(reason.render(language).chars().take(512).collect());
    record
}

#[cfg(test)]
thread_local! {
    static TEST_MONOTONIC_MICROS: std::cell::Cell<Option<u64>> = const {
        std::cell::Cell::new(None)
    };
}

pub(super) fn monotonic_micros() -> std::result::Result<u64, &'static str> {
    startup_monotonic_micros().map_err(|error| match error {
        Text::ClockUnreadable => "The desktop could not read its clock. Try the change again.",
        Text::ClockRange => "The desktop clock is outside its supported range. Restart SeedDesk.",
        _ => unreachable!("only clock errors originate here"),
    })
}

fn startup_monotonic_micros() -> std::result::Result<u64, Text> {
    #[cfg(test)]
    if let Some(now) = TEST_MONOTONIC_MICROS.with(std::cell::Cell::get) {
        return Ok(now);
    }
    // Behaviour time on CLOCK_MONOTONIC, which every generation of this boot
    // agrees on, so a set admitted by one generation expires in the next. A
    // reading of zero is a clock the kernel would not read.
    let time = seeddesk_core::clock::behaviour_monotonic();
    if time.is_zero() {
        return Err(Text::ClockUnreadable);
    }
    u64::try_from(time.as_micros()).map_err(|_| Text::ClockRange)
}

fn set_reply(completion: &StartupSetCompletion) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "version":3,"result":"autostart_set","set":completion,
    }))
    .expect("typed startup save reply")
}

fn valid_set_record(record: &StartupSetRecord, session: &str) -> bool {
    let completion = &record.completion;
    let valid_state = match completion.state {
        StartupSetState::Pending => completion.view.is_none() && completion.error.is_none(),
        StartupSetState::Succeeded => completion.view.is_some() && completion.error.is_none(),
        StartupSetState::Failed | StartupSetState::Unconfirmed => completion
            .error
            .as_ref()
            .is_some_and(|error| !error.is_empty()),
    };
    let view_valid = completion
        .view
        .as_ref()
        .is_none_or(|view| view.page == completion.page && valid_startup_view(view));
    valid_state
        && view_valid
        && completion.reference.session == session
        && session.len() == 32
        && session
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && session.bytes().any(|byte| byte != b'0')
        && !completion.entry.id.is_empty()
        && completion.entry.id.len() <= 255
        && !completion.entry.id.chars().any(char::is_control)
        && completion.page < entries::MAX_ENTRIES
        && record.admitted_micros.checked_add(SET_PATIENCE_MICROS) == Some(record.expires_micros)
        && completion
            .error
            .as_ref()
            .is_none_or(|error| error.chars().count() <= 512)
        && serde_json::from_value::<PersistentState>(record.expected.clone()).is_ok_and(|p| {
            p.autostart
                .get(&completion.entry.id)
                .copied()
                .unwrap_or_default()
                == completion.mode
        })
        && serde_json::to_vec(&record.expected).is_ok_and(|bytes| {
            bytes.len() <= seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
        })
        && serde_json::to_vec(completion).is_ok_and(|bytes| bytes.len() <= MAX_STARTUP_RECORD_BYTES)
        && set_reply(completion).len()
            <= seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
}

fn complete_set(
    state: &mut DesktopState,
    request: PersistentWriteId,
    outcome: StartupSetState,
    error: Option<Text>,
) {
    let mut startup = generation_state(state).autostart.clone();
    let Some(record) = startup.sets.iter_mut().find(|record| {
        record.completion.reference.request == request
            && record.completion.state == StartupSetState::Pending
    }) else {
        return;
    };
    record.completion.state = outcome;
    // This producer already stored only the first 512 characters in both
    // the receipt error and its latest current-view notice before localization.
    let error = error.map(|error| Text::RecordErrorExcerpt(Box::new(error)));
    record.completion.error = error.as_ref().map(|error| {
        error
            .render(persistent_state(state).locale.language)
            .chars()
            .take(512)
            .collect()
    });
    if startup.latest_set == Some(request) {
        startup.preferences_pending = false;
        startup.preferences_notice = record.completion.error.clone();
        startup.preferences_notice_text = error.clone();
    }
    let page = record.completion.page;
    let view = startup_view_for(state, &startup, page);
    let record = startup
        .sets
        .iter_mut()
        .find(|record| record.completion.reference.request == request)
        .expect("the completing startup save retains its record");
    record.completion.view = Some(view);
    if !valid_set_record(record, &startup.session) {
        record.completion.state = StartupSetState::Unconfirmed;
        record.completion.view = None;
        record.completion.error =
            Some(Text::SaveViewTooLarge.render(persistent_state(state).locale.language));
        if startup.latest_set == Some(request) {
            startup.preferences_notice = record.completion.error.clone();
            startup.preferences_notice_text = Some(Text::SaveViewTooLarge);
        }
    }
    assert!(valid_set_record(record, &startup.session));
    assert!(
        trim_startup_records(&mut startup, StartupRecordRef::Save(request)),
        "the startup save owns its bounded result"
    );
    update_generation_state(state, |g| g.autostart = startup);
}

fn expire_sets_at(state: &mut DesktopState, now: std::result::Result<u64, Text>) {
    let expired = generation_state(state)
        .autostart
        .sets
        .iter()
        .filter_map(|record| {
            (record.completion.state == StartupSetState::Pending
                && !now.as_ref().is_ok_and(|now| {
                    *now >= record.admitted_micros && *now < record.expires_micros
                }))
            .then_some(record.completion.reference.request)
        })
        .collect::<Vec<_>>();
    for request in expired {
        complete_set(
            state,
            request,
            StartupSetState::Unconfirmed,
            Some(Text::SaveUnconfirmed),
        );
    }
}

/// Whether `entry` is still the logical entry the latest complete catalog
/// shows under its filename. A replaced winning source, or a removal and
/// reappearance, carries a new incarnation; an in-place edit keeps its own.
fn entry_confirmed(startup: &StartupSession, entry: &StartupEntryRef) -> bool {
    startup.catalog_complete
        && startup
            .entry_identities
            .get(&entry.id)
            .is_some_and(|known| {
                known.incarnation == entry.incarnation
                    && startup
                        .rows
                        .iter()
                        .any(|row| row.entry.id == entry.id && row.entry.path == known.source)
            })
}

fn admit_set_at(
    state: &mut DesktopState,
    entry: StartupEntryRef,
    mode: StartupMode,
    page: usize,
    now: std::result::Result<u64, Text>,
) -> std::result::Result<StartupSetCompletion, Text> {
    let admitted_micros = now?;
    let expires_micros = admitted_micros
        .checked_add(SET_PATIENCE_MICROS)
        .ok_or(Text::SaveClockRange)?;
    let mut startup = generation_state(state).autostart.clone();
    if !entry_confirmed(&startup, &entry) {
        return Err(Text::EntryUnconfirmed);
    }
    if matches!(
        state.display_change,
        DisplayChange::Pending { .. } | DisplayChange::Saving { .. }
    ) {
        return Err(Text::DisplayPending);
    }
    if page >= entries::MAX_ENTRIES
        || (mode != StartupMode::Once
            && persistent_state(state).autostart.len() >= entries::MAX_ENTRIES
            && !persistent_state(state).autostart.contains_key(&entry.id))
    {
        return Err(Text::TooManyChoices);
    }
    let mut preferences = owned_persistent_state(state);
    if mode == StartupMode::Once {
        preferences.autostart.remove(&entry.id);
    } else {
        preferences.autostart.insert(entry.id.clone(), mode);
    }
    let expected = encode_private(&preferences);
    let completion = StartupSetCompletion {
        reference: StartupSetRef {
            session: startup.session.clone(),
            request: PersistentWriteId::allocate(),
        },
        entry,
        mode,
        page,
        state: StartupSetState::Pending,
        view: None,
        error: None,
    };
    let record = StartupSetRecord {
        completion: completion.clone(),
        expected: expected.clone(),
        admitted_micros,
        expires_micros,
    };
    if !valid_set_record(&record, &startup.session) {
        return Err(Text::SettingsFull);
    }
    startup.sets.push_back(record);
    if !trim_startup_records(
        &mut startup,
        StartupRecordRef::Save(completion.reference.request),
    ) {
        return Err(Text::OperationsPending);
    }
    startup.latest_set = Some(completion.reference.request);
    startup.preferences_pending = true;
    startup.preferences_notice = Some(Text::Saving.english());
    startup.preferences_notice_text = Some(Text::Saving);
    // The exact snapshot and its maximum completion envelope have custody
    // before either in-session preferences or the returned save action changes.
    update_generation_state(state, |g| g.autostart = startup);
    write_persistent_state(state, preferences);
    Ok(completion)
}

/// First validated restore initializes this process's scan owner; subsequent same-worker restores
/// (windows, outputs, app catalogs) must preserve its live receiver and receipt. Replacement
/// processes start without a scope and retire only carried work.
pub(super) fn initialize_autostart_scans_on_restore(state: &mut DesktopState) {
    initialize_startup_session(state);
    if APPEARANCE_RECOVERY.with(Cell::get) {
        update_generation_state(state, |generation| {
            generation.autostart.automatic_suppressed = true;
            generation.autostart.pending.clear();
        });
    }
    if SCAN_SCOPE.with(Cell::get).is_some() {
        return;
    }
    WORK.with(|work| work.borrow_mut().take());
    SCAN_SCOPE.with(|scope| scope.set(Some(SurfaceIdentity::new())));
    NEXT_SCAN.with(|next| next.set(0));
    let mut startup = generation_state(state).autostart.clone();
    startup.scans.clear();
    for record in &generation_state(state).autostart.scans {
        let record = if record.state == StartupScanState::Pending {
            scan_failed(
                record.clone(),
                Text::ScanInterrupted,
                persistent_state(state).locale.language,
            )
        } else {
            record.clone()
        };
        assert!(retain_scan(&mut startup, record));
    }
    update_generation_state(state, |g| g.autostart = startup);
}

fn startup_view(state: &DesktopState, page: usize) -> StartupView {
    let startup = &generation_state(state).autostart;
    startup_view_for(state, startup, page)
}

fn startup_view_for(state: &DesktopState, startup: &StartupSession, page: usize) -> StartupView {
    let preferences = persistent_state(state).autostart.clone();
    let tools = persistent_state(state).autostart_tools.clone();
    let language = persistent_state(state).locale.language;
    let rows = startup
        .rows
        .iter()
        .skip(page * PAGE_SIZE)
        .take(PAGE_SIZE)
        .map(|r| {
            let mode = preferences.get(&r.entry.id).copied().unwrap_or_default();
            StartupViewRow {
                id: r.entry.id.clone(),
                name: r.entry.name.chars().take(120).collect(),
                mode,
                status: if mode == StartupMode::Disabled {
                    Text::Disabled.render(language)
                } else {
                    text::present(r.status_text.as_ref(), &r.status, language)
                },
                detail: text::present(
                    r.evidence.detail_text.as_ref(),
                    &r.evidence.detail,
                    language,
                ),
                eligible: r.entry.reason.is_none(),
                command: r.entry.command.join(" ").chars().take(512).collect(),
                path: r.entry.path.to_string_lossy().chars().take(512).collect(),
                incarnation: if startup.catalog_complete {
                    startup
                        .entry_identities
                        .get(&r.entry.id)
                        .filter(|entry| entry.source == r.entry.path)
                        .map(|entry| entry.incarnation)
                } else {
                    None
                },
                desktop_tool: tools
                    .get(&r.entry.id)
                    .is_some_and(|choice| choice.desktop_tool),
            }
        })
        .collect();
    StartupView {
        rows,
        page,
        pages: startup.rows.len().div_ceil(PAGE_SIZE).max(1),
        busy: startup.preferences_pending || WORK.with(|work| work.borrow().is_some()),
        notice: startup
            .preferences_notice
            .as_ref()
            .map(|opaque| text::present(startup.preferences_notice_text.as_ref(), opaque, language))
            .or_else(|| {
                startup
                    .notice
                    .as_ref()
                    .map(|opaque| text::present(startup.notice_text.as_ref(), opaque, language))
            }),
    }
}

fn admit_scan_using(
    state: &mut DesktopState,
    scan: bool,
    page: usize,
    purpose: ScanPurpose,
    start: impl FnOnce(StartupSession, bool) -> Receiver<ScanResult>,
) -> std::result::Result<StartupScanRef, Text> {
    let occupied = WORK.with(|work| {
        work.borrow()
            .as_ref()
            .map(|work| (work.reference, work.purpose))
    });
    if let Some((reference, active_purpose)) = occupied {
        if purpose == ScanPurpose::Bootstrap {
            return Ok(reference);
        }
        if active_purpose == ScanPurpose::Foreground {
            return Err(Text::ScanBusy);
        }
    }
    let scope = SCAN_SCOPE.with(Cell::get).ok_or(Text::ScanUninitialized)?;
    let serial = NEXT_SCAN
        .with(Cell::get)
        .checked_add(1)
        .ok_or(Text::ScanLimit)?;
    if page >= entries::MAX_ENTRIES {
        return Err(Text::PageUnavailable);
    }
    let startup = generation_state(state).autostart.clone();
    if occupied.is_none()
        && startup
            .scans
            .iter()
            .any(|record| record.state == StartupScanState::Pending)
    {
        return Err(Text::ScanWorkerLost);
    }
    let scan = scan || !startup.scanned || !startup.catalog_complete;
    let reference = StartupScanRef { scope, serial };
    let record = StartupScanRecord {
        reference,
        kind: if scan {
            StartupScanKind::Catalog
        } else {
            StartupScanKind::Reports
        },
        page,
        state: StartupScanState::Pending,
        view: None,
        error: None,
    };
    let mut updated = startup.clone();
    if let Some((previous, _)) = occupied {
        let Some(old) = updated
            .scans
            .iter()
            .find(|r| r.reference == previous)
            .cloned()
        else {
            return Err(Text::ScanOwnershipLost);
        };
        if !retain_scan(
            &mut updated,
            scan_failed(
                old,
                Text::ScanReplaced,
                persistent_state(state).locale.language,
            ),
        ) {
            return Err(Text::ScanRetentionFailed);
        }
    }
    if !retain_scan(&mut updated, record) {
        return Err(Text::ScanRetentionFailed);
    }
    // Reserve identity and Pending before invoking a worker constructor.
    NEXT_SCAN.with(|next| next.set(serial));
    update_generation_state(state, |g| g.autostart = updated);
    WORK.with(|work| work.borrow_mut().take());
    let reply = start(startup, scan);
    WORK.with(|work| {
        *work.borrow_mut() = Some(ScanWorker {
            reference,
            purpose,
            reply,
        })
    });
    Ok(reference)
}

fn install_owned_scan(
    state: &mut DesktopState,
    reference: StartupScanRef,
    result: ScanResult,
) -> bool {
    let current = SCAN_SCOPE.with(Cell::get);
    let Some(mut record) = generation_state(state)
        .autostart
        .scans
        .iter()
        .find(|r| r.reference == reference && r.state == StartupScanState::Pending)
        .cloned()
    else {
        return false;
    };
    if current != Some(reference.scope) {
        return false;
    }
    let error = result.error.as_ref().map(|opaque| {
        text::present(
            result.error_text.as_ref(),
            opaque,
            persistent_state(state).locale.language,
        )
    });
    if record.kind == StartupScanKind::Catalog && error.is_some() {
        update_generation_state(state, |g| g.autostart.catalog_complete = false);
    }
    install_scan(state, result);
    record.view = Some(startup_view(state, record.page));
    record.state = if error.is_some() {
        StartupScanState::Failed
    } else {
        StartupScanState::Succeeded
    };
    record.error = error.map(|reason| reason.chars().take(512).collect());
    if !scan_record_fits(&record) {
        record = scan_failed(
            record,
            Text::ScanViewTooLarge,
            persistent_state(state).locale.language,
        );
    }
    let mut startup = generation_state(state).autostart.clone();
    assert!(
        retain_scan(&mut startup, record),
        "the bounded scan result must fit its reserved ledger"
    );
    update_generation_state(state, |g| g.autostart = startup);
    true
}

pub(super) fn autostart_application() -> ApplicationSpec {
    ApplicationSpec {
        launcher: None,
        id: AUTOSTART_APPLICATION_ID.into(),
        source: ApplicationSource::Bundled {
            artifact: SESSION_BUS_HOLDER_ARTIFACT.into(),
        },
        arguments: cooperation::launch_arguments(None)
            .into_iter()
            .chain([
                ApplicationValue::Literal {
                    text: PROCESS_SELF_EXECUTABLE.into(),
                },
                ApplicationValue::Literal {
                    text: "--seeddesk-autostart-launch".into(),
                },
                ApplicationValue::LaunchParameter {
                    name: "plan".into(),
                    prefix: String::new(),
                    suffix: String::new(),
                },
            ])
            .collect(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: program_environment([]),
        display_server: ApplicationDisplayServer::XWayland,
        background: None,
    }
}

fn runtime_enabled() -> bool {
    !cfg!(test) && session_home().is_some() && SESSION_BUS_CONFIG.get().is_some()
}

fn begin_work(
    state: &mut DesktopState,
    scan: bool,
    page: usize,
    purpose: ScanPurpose,
) -> std::result::Result<StartupScanRef, Text> {
    if !runtime_enabled() {
        return Err(Text::RuntimeUnavailable);
    }
    let home = session_home().ok_or(Text::HomeUnavailable)?.to_path_buf();
    admit_scan_using(state, scan, page, purpose, |startup, scan| {
        start_scan_worker(home, startup, scan)
    })
}

// Only the launcher's fixed machine tokens select presentation messages.
// Unknown/external report bytes remain the same unavailable-result case.
fn report_text(status: Option<&str>) -> Text {
    match status {
        Some("starting") => Text::ReportStarting,
        Some("running") => Text::ReportRunning,
        Some("success") => Text::ReportSuccess,
        Some("failed") => Text::ReportFailed,
        Some(s) if s.starts_with("signal:") => Text::ReportSignal(s[7..].into()),
        Some(s) if s.starts_with("exit:") => Text::ReportExit(s[5..].into()),
        _ => Text::ReportUnavailable,
    }
}

fn start_scan_worker(home: PathBuf, startup: StartupSession, scan: bool) -> Receiver<ScanResult> {
    let directories = entries::directories(
        &home,
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        std::env::var("XDG_CONFIG_DIRS").ok().as_deref(),
    );
    let search = entries::search_path(&home);
    let uid = unsafe { libc::getuid() };
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    let report_root = session_runtime_root(uid)
        .join("autostart")
        .join(&startup.session);
    let (sender, receiver) = mpsc::sync_channel(1);
    let failure_sender = sender.clone();
    match std::thread::Builder::new()
        .name("autostart-observer".into())
        .spawn(move || {
            let mut result = ScanResult {
                rows: None,
                reports: BTreeMap::new(),
                error: None,
                error_text: None,
                complete: true,
            };
            if let Err(e) = fs::create_dir_all(&report_root) {
                result.error_text = Some(Text::PrepareResults(e.to_string()));
                result.error = result.error_text.as_ref().map(Text::english);
            } else if scan {
                let (catalog, error) = entries::scan_owned(&directories, &search);
                result.error = error.as_ref().map(Text::english);
                result.error_text = error;
                let observations =
                    autostart_observation::observe(Path::new("/proc"), &runtime, uid);
                result.complete = observations.complete();
                result.rows = Some(
                    catalog
                        .into_iter()
                        .map(|entry| {
                            let evidence = observations.classify(&entry);
                            StartupRow::observed(entry, evidence)
                        })
                        .collect(),
                );
            }
            for (id, attempt) in startup.attempts {
                // Registered launches have no launcher report or filesystem
                // observer. Only a broker failure can change their status.
                let Some(report) = attempt.report else {
                    continue;
                };
                let status = entries::read_bounded(&report, 256)
                    .ok()
                    .and_then(|s| String::from_utf8(s).ok());
                let text = report_text(status.as_deref());
                result.reports.insert(
                    id,
                    ObservedStartupReport {
                        report,
                        status: text.english(),
                        status_text: Some(text),
                    },
                );
            }
            let _ = sender.send(result);
        }) {
        Ok(_) => {}
        Err(error) => {
            eprintln!("autostart_worker_failed: {error}");
            let _ = failure_sender.send(ScanResult {
                rows: None,
                reports: BTreeMap::new(),
                error: Some(Text::InspectorStartFailed.english()),
                error_text: Some(Text::InspectorStartFailed),
                complete: true,
            });
        }
    }
    receiver
}

/// Create the real-session identity and capture the only records that may
/// enter its initial queue. A nonempty migrated session never acquires a new
/// snapshot, even when its old initial scan has not finished yet.
fn initialize_startup_session(state: &mut DesktopState) {
    if !generation_state(state).autostart.session.is_empty() {
        return;
    }
    let p = persistent_state(state);
    let snapshot = p
        .background_portal
        .records
        .iter()
        .filter_map(|record| record.startup.as_ref())
        .filter(|record| {
            record.enabled
                && record.validate().is_ok()
                && p.autostart.get(&background_startup_key(&record.principal))
                    == Some(&StartupMode::Separate)
        })
        .cloned()
        .collect();
    update_generation_state(state, |g| {
        g.autostart.session = uuid::Uuid::new_v4().simple().to_string();
        g.autostart.background_snapshot = Some(snapshot);
    });
}

pub(super) fn background_startup_key(principal: &RegisteredPrincipalId) -> String {
    format!("registered/{}", principal.as_str())
}

fn snapshot_background_recipes(state: &DesktopState) -> Vec<ResolvedDefaultRecipe> {
    let catalog = catalog_applications();
    let environment = repository_application_environment();
    generation_state(state)
        .autostart
        .background_snapshot
        .iter()
        .flatten()
        .filter_map(|record| {
            background_startup::resolve_default_recipe(record, &catalog, &environment).ok()
        })
        .collect()
}

fn managed_startup_decision(
    recipe: &ResolvedDefaultRecipe,
    startup: &StartupSession,
    rows: &[StartupRow],
    choices: &BTreeMap<String, StartupMode>,
    bootstrap: bool,
    include_attempts: bool,
) -> ManagedStartupDecision {
    let xdg = rows
        .iter()
        .map(|row| XdgStartupChoice {
            entry: &row.entry,
            mode: choices.get(&row.entry.id).copied().unwrap_or_default(),
        })
        .collect::<Vec<_>>();
    let attempts = startup
        .attempts
        .iter()
        .filter(|_| include_attempts)
        .map(|(key, attempt)| StartupAttemptEvidence {
            key,
            command: &attempt.command,
            dbus_name: attempt.dbus_name.as_deref(),
        })
        .collect::<Vec<_>>();
    // Pass None: the generation must not guess the broker's leased executable path.
    let target = recipe.observation_target(None);
    let evidence = Evidence::new(Presence::Unknown, Text::ProcessUnknown);
    let context = StartupDecisionContext {
        mode: choices
            .get(&recipe.ledger_key())
            .copied()
            .unwrap_or_default(),
        evidence: &evidence,
        xdg_complete: startup.catalog_complete,
        xdg: &xdg,
        xdg_aliases: &[],
        target: target.as_ref(),
        attempts: &attempts,
    };
    if bootstrap {
        let original = startup
            .background_snapshot
            .iter()
            .flatten()
            .find(|record| record.principal == recipe.record.principal);
        background_startup::bootstrap_decision(recipe, startup.scanned, original, &context)
    } else {
        background_startup::attempt_decision(recipe, &context)
    }
}

fn queue_background_entries(
    startup: &mut StartupSession,
    rows: &[StartupRow],
    choices: &BTreeMap<String, StartupMode>,
    recipes: &[ResolvedDefaultRecipe],
) {
    for recipe in recipes {
        if startup.pending.len() >= entries::MAX_ENTRIES {
            break;
        }
        let key = recipe.ledger_key();
        if !startup.pending.contains(&key)
            && managed_startup_decision(recipe, startup, rows, choices, true, true)
                == ManagedStartupDecision::Ready
        {
            startup.pending.push_back(key);
        }
    }
}

/// Whether the current default can be enabled for the next login. Current
/// attempts are deliberately excluded: having requested it this session does
/// not invalidate a still-applicable saved permission.
pub(super) fn background_startup_eligible(
    state: &DesktopState,
    recipe: &RegisteredStartupRecipe,
) -> bool {
    let catalog = catalog_applications();
    let environment = repository_application_environment();
    if background_startup::default_recipe_for_request(
        &recipe.application_id,
        &catalog,
        &environment,
        &[],
        false,
    )
    .as_ref()
        != Ok(recipe)
    {
        return false;
    }
    let record = ManagedStartupEntry {
        principal: recipe.application_id.clone(),
        recipe: recipe.clone(),
        enabled: true,
    };
    let Ok(resolved) = background_startup::resolve_default_recipe(&record, &catalog, &environment)
    else {
        return false;
    };
    let startup = &generation_state(state).autostart;
    managed_startup_decision(
        &resolved,
        startup,
        &startup.rows,
        &persistent_state(state).autostart,
        false,
        false,
    ) == ManagedStartupDecision::Ready
}

#[cfg(test)]
pub(super) fn background_startup_status(
    state: &DesktopState,
    principal: &RegisteredPrincipalId,
) -> Option<ManagedStartupStatus> {
    generation_state(state)
        .autostart
        .attempts
        .get(&background_startup_key(principal))?
        .managed
        .as_ref()
        .map(|attempt| attempt.status.clone())
}

fn start_background_entry(state: &mut DesktopState, id: &str) -> DesktopAction {
    let s = generation_state(state).autostart.clone();
    let p = persistent_state(state);
    let Some(original) = s
        .background_snapshot
        .iter()
        .flatten()
        .find(|record| background_startup_key(&record.principal) == id)
    else {
        return DesktopAction::None;
    };
    // A queued record is rechecked against the latest durable choice. Saving
    // a replacement recipe never promotes it into the old snapshot's queue.
    let Some(current) = p
        .background_portal
        .records
        .iter()
        .filter_map(|record| record.startup.as_ref())
        .find(|record| record.principal == original.principal && record.recipe == original.recipe)
    else {
        return DesktopAction::None;
    };
    let Ok(recipe) = background_startup::resolve_default_recipe(
        current,
        &catalog_applications(),
        &repository_application_environment(),
    ) else {
        return DesktopAction::None;
    };
    if managed_startup_decision(&recipe, &s, &s.rows, &p.autostart, false, true)
        != ManagedStartupDecision::Ready
    {
        return DesktopAction::None;
    }
    if s.launches >= 1024 || s.attempts.len() >= entries::MAX_ENTRIES {
        update_generation_state(state, |g| {
            g.autostart.notice = Some(Text::LaunchLimit.english());
            g.autostart.notice_text = Some(Text::LaunchLimit);
        });
        return DesktopAction::None;
    }
    let output = sized_outputs(state).first().copied().unwrap_or_else(|| {
        ShellOutput::sized(Rect {
            x: 0,
            y: 0,
            width: 1024,
            height: 768,
        })
    });
    let mut action = launch_application_with_activation_source(
        recipe.record.principal.as_str(),
        centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
        LaunchSize::Program,
        BTreeMap::new(),
        LaunchActivationTarget::RegisteredApplication,
        LaunchActivationSource::Background,
    );
    let token = SurfaceIdentity::new();
    if let DesktopAction::LaunchApplication {
        service_context,
        parameters,
        ..
    } = &mut action
    {
        // The approved catalog default receives no caller payload or optional
        // launch parameters. Its full registry environment remains unchanged.
        parameters.clear();
        service_context.insert(
            BACKGROUND_STARTUP_TOKEN.into(),
            serde_json::to_string(&token).expect("startup attempt token"),
        );
    }
    update_generation_state(state, |g| {
        g.autostart.launches += 1;
        g.autostart.attempts.insert(
            id.into(),
            StartupAttempt {
                command: Vec::new(),
                dbus_name: None,
                report: None,
                managed: Some(ManagedStartupAttempt {
                    recipe: recipe.record.recipe,
                    token,
                    context: None,
                    status: ManagedStartupStatus::Requested,
                }),
            },
        );
    });
    action
}

/// Called after the generic launch tagger. Match the exact attempt token and
/// registered principal, then retain the context it allocated for the broker.
pub(super) fn background_startup_launch_registered(
    state: &mut DesktopState,
    action: &DesktopAction,
) {
    match action {
        DesktopAction::LaunchApplication {
            application_id,
            launch_context,
            service_context,
            activation_source,
            ..
        } if *launch_context != 0 && *activation_source == LaunchActivationSource::Background => {
            let Some(token) = service_context
                .get(BACKGROUND_STARTUP_TOKEN)
                .and_then(|value| serde_json::from_str::<SurfaceIdentity>(value).ok())
            else {
                return;
            };
            update_generation_state(state, |g| {
                for attempt in g
                    .autostart
                    .attempts
                    .values_mut()
                    .filter_map(|a| a.managed.as_mut())
                {
                    if attempt.token == token
                        && attempt.recipe.application_id.as_str() == application_id
                        && attempt.context.is_none()
                    {
                        attempt.context = Some(*launch_context);
                    }
                }
            });
        }
        DesktopAction::Batch { actions } => {
            for action in actions {
                background_startup_launch_registered(state, action);
            }
        }
        _ => {}
    }
}

/// Called by the generic launch tagger with the context it gave one launch:
/// an XDG entry's launch is remembered as that entry's.
pub(super) fn autostart_launch_registered(
    state: &mut DesktopState,
    service_context: &BTreeMap<String, String>,
    context: u64,
) {
    let Some(id) = service_context.get(AUTOSTART_ENTRY_CONTEXT) else {
        return;
    };
    if context == 0 {
        return;
    }
    update_generation_state(state, |g| {
        let launches = &mut g.autostart.entry_launches;
        if launches.len() < MAX_ENTRY_LAUNCHES || launches.contains_key(&context) {
            launches.insert(context, id.clone());
        }
    });
}

/// The most entry launches one session remembers: as many as it may start.
const MAX_ENTRY_LAUNCHES: usize = 1024;

pub(super) fn startup_entry_id(state: &DesktopState, owner: &DesktopToolOwner) -> Option<String> {
    if owner.launch_context == 0 {
        return None;
    }
    generation_state(state)
        .autostart
        .entry_launches
        .get(&owner.launch_context)
        .cloned()
}

/// What a tool question or a screen-copy indicator calls the startup entry
/// whose launch `owner` is: the entry's own name, never the helper every
/// entry is started through.
pub(super) fn startup_entry_label(
    state: &DesktopState,
    owner: &DesktopToolOwner,
) -> Option<String> {
    let id = startup_entry_id(state, owner)?;
    let name = generation_state(state)
        .autostart
        .rows
        .iter()
        .find(|row| row.entry.id == id)
        .map(|row| row.entry.name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.strip_suffix(".desktop").unwrap_or(&id).to_owned());
    Some(name.chars().take(120).collect())
}

pub(super) fn remembered_startup_tool_answer(
    state: &DesktopState,
    request: &DesktopToolRequest,
) -> Option<bool> {
    let id = startup_entry_id(state, &request.owner)?;
    persistent_state(state)
        .autostart_tools
        .get(&id)?
        .answers
        .get(&request.tool)
        .copied()
}

pub(super) fn settle_startup_tool_answers(state: &DesktopState) -> DesktopAction {
    desktop_actions(state.desktop_tools.requests.iter().filter_map(|request| {
        remembered_startup_tool_answer(state, request).map(|allow| {
            DesktopAction::AnswerDesktopTool {
                request: request.id,
                allow,
            }
        })
    }))
}

/// Persists **Always allow** or **Always block** for a startup entry so it is not asked again.
/// Per-run answers and non-startup launches hold only while running in the broker.
pub(super) fn remember_startup_tool_answer(
    state: &mut DesktopState,
    request: &DesktopToolRequest,
    allow: bool,
) {
    let Some(id) = startup_entry_id(state, &request.owner) else {
        return;
    };
    let tools = &persistent_state(state).autostart_tools;
    if !tools.contains_key(&id) && tools.len() >= entries::MAX_ENTRIES {
        return;
    }
    update_persistent_state(state, |preferences| {
        preferences
            .autostart_tools
            .entry(id)
            .or_default()
            .answers
            .insert(request.tool, allow);
    });
}

/// The person stopped a screen copier: when it is a startup entry's, the
/// entry's kept answer to screen copy goes too, so it asks again rather than
/// being allowed at its next copy or login.
pub(super) fn forget_startup_screen_copy(state: &mut DesktopState, copier: u64) {
    let Some(id) = state
        .desktop_tools
        .copiers
        .iter()
        .find(|held| held.id == copier)
        .and_then(|held| startup_entry_id(state, &held.owner))
    else {
        return;
    };
    if !persistent_state(state)
        .autostart_tools
        .get(&id)
        .is_some_and(|choice| choice.answers.contains_key(&DesktopTool::ScreenCopy))
    {
        return;
    }
    update_persistent_state(state, |preferences| {
        if let Some(choice) = preferences.autostart_tools.get_mut(&id) {
            choice.answers.remove(&DesktopTool::ScreenCopy);
            if choice.is_empty() {
                preferences.autostart_tools.remove(&id);
            }
        }
    });
}

pub(super) fn background_startup_launch_failed(
    state: &mut DesktopState,
    context: u64,
    reason: ApplicationLaunchFailureKind,
) {
    if context == 0 {
        return;
    }
    update_generation_state(state, |g| {
        for attempt in g
            .autostart
            .attempts
            .values_mut()
            .filter_map(|a| a.managed.as_mut())
        {
            if attempt.context == Some(context) && attempt.status == ManagedStartupStatus::Requested
            {
                attempt.status = ManagedStartupStatus::Failed(reason);
            }
        }
    });
}

pub(super) fn autostart_wake_pending(state: &DesktopState) -> bool {
    if !runtime_enabled() {
        return false;
    }
    let generation = generation_state(state);
    let startup = &generation.autostart;
    !startup.scanned
        || !startup.pending.is_empty()
        || WORK.with(|w| w.borrow().is_some())
        || startup
            .sets
            .iter()
            .any(|record| record.completion.state == StartupSetState::Pending)
}

pub(super) fn schedule_autostart(state: &mut DesktopState) {
    if !runtime_enabled() {
        return;
    }
    let startup = generation_state(state).autostart.clone();
    if !startup.scanned
        || !startup.pending.is_empty()
        || WORK.with(|w| w.borrow().is_some())
        || startup
            .sets
            .iter()
            .any(|record| record.completion.state == StartupSetState::Pending)
    {
        request_wake(state, 200_000);
    }
}

pub(super) fn autostart_preferences_saved(
    state: &mut DesktopState,
    request: Option<PersistentWriteId>,
    saved: &serde_json::Value,
    error: Option<&str>,
) {
    preferences_saved_at(state, request, saved, error, startup_monotonic_micros());
}

fn preferences_saved_at(
    state: &mut DesktopState,
    request: Option<PersistentWriteId>,
    saved: &serde_json::Value,
    error: Option<&str>,
    now: std::result::Result<u64, Text>,
) {
    expire_sets_at(state, now);
    if let Some(request) = request {
        let startup = &generation_state(state).autostart;
        let matches = startup.sets.iter().any(|record| {
            record.completion.reference.request == request
                && record.completion.reference.session == startup.session
                && record.completion.state == StartupSetState::Pending
                && record.expected == *saved
        });
        if matches {
            complete_set(
                state,
                request,
                if error.is_none() {
                    StartupSetState::Succeeded
                } else {
                    StartupSetState::Failed
                },
                error.map(|error| Text::SaveFailed(error.into())),
            );
        }
        return;
    }
    if generation_state(state).autostart.latest_set.is_some() {
        return;
    }
    let Ok(saved) = serde_json::from_value::<PersistentState>(saved.clone()) else {
        return;
    };
    if saved.autostart != persistent_state(state).autostart {
        return;
    }
    update_generation_state(state, |g| {
        g.autostart.preferences_pending = false;
        g.autostart.preferences_notice_text = error.map(|error| Text::SaveFailed(error.into()));
        g.autostart.preferences_notice = g
            .autostart
            .preferences_notice_text
            .as_ref()
            .map(Text::english);
    });
}

pub(super) fn drive_autostart(state: &mut DesktopState) -> DesktopAction {
    expire_sets_at(state, startup_monotonic_micros());
    if !runtime_enabled() {
        return DesktopAction::None;
    }
    initialize_startup_session(state);
    poll_scan(state);
    if !generation_state(state).autostart.scanned {
        let _ = begin_work(state, true, 0, ScanPurpose::Bootstrap);
        return DesktopAction::None;
    }
    let id = generation_state(state).autostart.pending.front().cloned();
    if let Some(id) = id {
        update_generation_state(state, |g| {
            g.autostart.pending.pop_front();
        });
        // The pending queue is consumed independently of process lifetime.
        return start_entry(state, &id, false);
    }
    DesktopAction::None
}

fn poll_scan(state: &mut DesktopState) -> bool {
    let result = WORK.with(|w| {
        let mut held = w.borrow_mut();
        match held.as_ref()?.reply.try_recv() {
            Ok(result) => {
                let reference = held.take()?.reference;
                Some((reference, result))
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let reference = held.take()?.reference;
                Some((
                    reference,
                    ScanResult {
                        rows: None,
                        reports: BTreeMap::new(),
                        error: Some(Text::InspectorStopped.english()),
                        error_text: Some(Text::InspectorStopped),
                        complete: true,
                    },
                ))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    });
    result.is_some_and(|(reference, result)| install_owned_scan(state, reference, result))
}

fn reconcile_entry_identities(startup: &mut StartupSession, rows: &[StartupRow], complete: bool) {
    startup.catalog_complete = false;
    if !complete {
        return;
    }
    let mut seen = BTreeSet::new();
    let valid = rows.iter().all(|row| {
        !row.entry.id.is_empty()
            && row.entry.id.len() <= 255
            && !row.entry.id.chars().any(char::is_control)
            && row.entry.path.to_str().is_some_and(|path| {
                !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control)
            })
            && seen.insert(row.entry.id.clone())
    });
    if !valid {
        return;
    }
    let identities = rows
        .iter()
        .map(|row| {
            let incarnation = startup
                .entry_identities
                .get(&row.entry.id)
                .filter(|old| old.source == row.entry.path)
                .map(|old| old.incarnation)
                .unwrap_or_else(SurfaceIdentity::new);
            (
                row.entry.id.clone(),
                StartupEntryIdentity {
                    source: row.entry.path.clone(),
                    incarnation,
                },
            )
        })
        .collect();
    // Editing a desktop file in place preserves its logical entry. A changed
    // winning source (for example a new per-user override), or an observed
    // complete removal followed by reappearance, creates a new incarnation.
    startup.entry_identities = identities;
    startup.catalog_complete = true;
}

fn install_scan(state: &mut DesktopState, result: ScanResult) {
    if let Some(rows) = &result.rows {
        eprintln!("autostart_scan_finished entries={} eligible={} absent={} running={} unknown={} failed={}", rows.len(), rows.iter().filter(|r| r.entry.reason.is_none()).count(), rows.iter().filter(|r| r.evidence.presence == Presence::Absent).count(), rows.iter().filter(|r| r.evidence.presence == Presence::Running).count(), rows.iter().filter(|r| r.evidence.presence == Presence::Unknown).count(), result.error.is_some());
    }
    let choices = persistent_state(state).autostart.clone();
    let managed = snapshot_background_recipes(state);
    let complete_catalog = result.error.is_none();
    let now = startup_monotonic_micros().ok();
    let mut settling = false;
    update_generation_state(state, |g| {
        let s = &mut g.autostart;
        if result.rows.is_some() || result.error.is_some() {
            s.notice = result.error;
            s.notice_text = result.error_text;
        }
        if let Some(mut rows) = result.rows {
            reconcile_entry_identities(s, &rows, complete_catalog);
            // Incomplete readings show rows and retry while patience lasts because automatic
            // startup decides once per session and cannot prove absence. If the clock is
            // unreadable, decide immediately and conservatively.
            let incomplete = !s.scanned && s.notice.is_none() && !result.complete;
            if incomplete && s.incomplete_since.is_none() {
                s.incomplete_since = now;
            }
            settling = incomplete
                && s.incomplete_since.zip(now).is_some_and(|(since, now)| {
                    u128::from(now.saturating_sub(since)) < INCOMPLETE_EVIDENCE_PATIENCE.as_micros()
                });
            if settling {
                s.incomplete_readings = s.incomplete_readings.saturating_add(1);
            }
            if !s.scanned && !s.automatic_suppressed && !settling && s.notice.is_none() {
                for row in &rows {
                    if row.entry.reason.is_none() && !s.attempts.contains_key(&row.entry.id) {
                        let mode = choices.get(&row.entry.id).copied().unwrap_or_default();
                        if mode == StartupMode::Separate
                            || (mode == StartupMode::Once
                                && row.evidence.presence == Presence::Absent)
                        {
                            s.pending.push_back(row.entry.id.clone());
                        }
                    }
                }
            }
            if !s.scanned && !s.automatic_suppressed && !settling && s.notice.is_none() {
                queue_background_entries(s, &rows, &choices, &managed);
            }
            // Rescans replace observations, never the once-per-session ledger.
            for row in &mut rows {
                if let Some(previous) = s.rows.iter().find(|r| r.entry.id == row.entry.id) {
                    if s.attempts.contains_key(&row.entry.id) {
                        row.status.clone_from(&previous.status);
                        row.status_text.clone_from(&previous.status_text);
                    }
                }
            }
            s.rows = Rc::new(rows);
        }
        s.scanned = !settling;
        let attempts = &s.attempts;
        for row in Rc::make_mut(&mut s.rows) {
            if let Some(report) = result.reports.get(&row.entry.id).filter(|report| {
                attempts
                    .get(&row.entry.id)
                    .is_some_and(|attempt| attempt.report.as_ref() == Some(&report.report))
            }) {
                row.status.clone_from(&report.status);
                row.status_text.clone_from(&report.status_text);
            }
        }
    });
    if settling {
        let startup = &generation_state(state).autostart;
        eprintln!(
            "autostart_reading_incomplete reading={} waited_ms={} patience_ms={}",
            startup.incomplete_readings,
            startup
                .incomplete_since
                .zip(now)
                .map_or(0, |(since, now)| now.saturating_sub(since) / 1_000),
            INCOMPLETE_EVIDENCE_PATIENCE.as_millis()
        );
    }
}

fn start_entry(state: &mut DesktopState, id: &str, manual: bool) -> DesktopAction {
    if !manual && generation_state(state).autostart.automatic_suppressed {
        return DesktopAction::None;
    }
    if id.starts_with("registered/") {
        // Managed records are dispatched only from the original automatic
        // queue. Grants, saves and manual XDG service calls never launch them.
        return if manual {
            DesktopAction::None
        } else {
            start_background_entry(state, id)
        };
    }
    let s = generation_state(state).autostart.clone();
    let Some(row) = s.rows.iter().find(|r| r.entry.id == id) else {
        return DesktopAction::None;
    };
    let mode = persistent_state(state)
        .autostart
        .get(id)
        .copied()
        .unwrap_or_default();
    if row.entry.reason.is_some()
        || (!manual && (mode == StartupMode::Disabled || s.attempts.contains_key(id)))
    {
        return DesktopAction::None;
    }
    if !manual && mode == StartupMode::Once && row.evidence.presence != Presence::Absent {
        return DesktopAction::None;
    }
    if !manual
        && mode == StartupMode::Once
        && s.attempts.values().any(|a| {
            (a.dbus_name.is_some() && a.dbus_name == row.entry.dbus_name)
                || (!a.command.is_empty() && a.command == row.entry.command)
        })
    {
        update_generation_state(state, |g| {
            if let Some(r) = Rc::make_mut(&mut g.autostart.rows)
                .iter_mut()
                .find(|r| r.entry.id == id)
            {
                r.status = Text::EquivalentAttempt.english();
                r.status_text = Some(Text::EquivalentAttempt);
            }
        });
        return DesktopAction::None;
    }
    if s.launches >= 1024
        || (s.attempts.len() >= entries::MAX_ENTRIES && !s.attempts.contains_key(id))
    {
        update_generation_state(state, |g| {
            g.autostart.notice = Some(Text::LaunchLimit.english());
            g.autostart.notice_text = Some(Text::LaunchLimit);
        });
        return DesktopAction::None;
    }
    let uid = unsafe { libc::getuid() };
    let report = session_runtime_root(uid)
        .join("autostart")
        .join(&s.session)
        .join(uuid::Uuid::new_v4().simple().to_string());
    let output = sized_outputs(state).first().copied().unwrap_or_else(|| {
        ShellOutput::sized(Rect {
            x: 0,
            y: 0,
            width: 1024,
            height: 768,
        })
    });
    // Separate always executes the entry's command on its own private bus.
    // It must not reuse an existing owner through explicit D-Bus activation.
    let separate = mode == StartupMode::Separate;
    let dbus_name = row.entry.dbus_name.as_ref().filter(|_| !separate);
    let plan = serde_json::json!({"command": row.entry.command, "directory": row.entry.directory, "dbus_name": dbus_name, "report": report});
    // The entry comes from the generation's startup scan. Preserve its stable
    // application ID through the generic helper, including terminal entries.
    let application_id = row
        .entry
        .id
        .strip_suffix(".desktop")
        .filter(|id| !id.is_empty() && id.len() <= 248 && !id.chars().any(char::is_control));
    let in_terminal = row.entry.terminal && dbus_name.is_none();
    let mut action = if in_terminal {
        launch_desktop_command_with_cooperation(
            &terminal_command(&row.entry, &report),
            true,
            application_id,
            output,
            separate,
        )
    } else {
        let mut parameters = BTreeMap::from([(
            "plan".into(),
            serde_json::to_vec(&plan).expect("startup plan"),
        )]);
        if separate {
            cooperation::disable(&mut parameters);
        }
        if validate_launch_parameters(&autostart_application(), &parameters).is_err() {
            DesktopAction::None
        } else {
            let mut target = LaunchActivationTarget::ApplicationId {
                app_id: row
                    .entry
                    .id
                    .strip_suffix(".desktop")
                    .unwrap_or(&row.entry.id)
                    .into(),
            };
            if seeddesk_core::desktop_protocol::validate_launch_activation_target(&target).is_err()
            {
                target = LaunchActivationTarget::RegisteredApplication;
            }
            launch_application_with_activation(
                AUTOSTART_APPLICATION_ID,
                centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
                LaunchSize::Program,
                parameters,
                target,
            )
        }
    };
    let marked = persistent_state(state)
        .autostart_tools
        .get(id)
        .is_some_and(|choice| choice.desktop_tool);
    if let DesktopAction::LaunchApplication {
        activation_source,
        service_context,
        desktop_tools,
        ..
    } = &mut action
    {
        *activation_source = LaunchActivationSource::Background;
        // Only entries marked desktop tools skip prompts at login, except terminal entries
        // (`!in_terminal`) which get no more privilege than the terminal itself. Unmarked entries
        // prompt once and persist via `settle_startup_tool_answers`.
        *desktop_tools = marked && !in_terminal;
        if let Some(id) = application_id {
            service_context.insert("desktop_application".into(), id.into());
        }
        if id.len() <= 256 && !id.chars().any(char::is_control) {
            service_context.insert(AUTOSTART_ENTRY_CONTEXT.into(), id.into());
        }
    }
    // State and action cross the same broker transaction. Restoring a candidate
    // can never dispatch an action, and rejection leaves this ledger untouched.
    update_generation_state(state, |g| {
        g.autostart.launches += 1;
        g.autostart.attempts.insert(
            id.into(),
            StartupAttempt {
                command: row.entry.command.clone(),
                dbus_name: row.entry.dbus_name.clone(),
                report: Some(report),
                managed: None,
            },
        );
        if let Some(r) = Rc::make_mut(&mut g.autostart.rows)
            .iter_mut()
            .find(|r| r.entry.id == id)
        {
            r.status_text = Some(if matches!(action, DesktopAction::None) {
                Text::LaunchPreparationFailed
            } else {
                Text::LaunchRequested
            });
            r.status = r
                .status_text
                .as_ref()
                .expect("owned launch status")
                .english();
        }
    });
    action
}

fn terminal_command(entry: &StartupEntry, report: &Path) -> Vec<String> {
    let quote =
        |s: &[u8]| String::from_utf8(shell_quoted_bytes(s)).expect("startup arguments are text");
    let path = quote(report.as_os_str().as_bytes());
    let cd = entry
        .directory
        .as_ref()
        .map(|p| format!("cd -- {} || exit 126; ", quote(p.as_os_str().as_bytes())))
        .unwrap_or_default();
    let command = entry
        .command
        .iter()
        .map(|s| quote(s.as_bytes()))
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!(
        r#"unset XDG_ACTIVATION_TOKEN DESKTOP_STARTUP_ID; printf running > {path}.new && mv -- {path}.new {path}; ({cd}{command}); result=$?; if [ "$result" -eq 0 ]; then printf success > {path}.new && mv -- {path}.new {path}; else printf 'exit:%s' "$result" > {path}.new && mv -- {path}.new {path}; fi; exit "$result""#
    );
    vec!["/bin/sh".into(), "-c".into(), script]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    service: String,
    version: u32,
    operation: String,
    #[serde(default)]
    page: usize,
    #[serde(default)]
    id: String,
    mode: Option<StartupMode>,
    #[serde(default)]
    scan: Option<StartupScanRef>,
    #[serde(default)]
    entry: Option<StartupEntryRef>,
    #[serde(default)]
    set: Option<StartupSetRef>,
    /// Version 3's `tools`: whether the entry is marked a desktop tool.
    #[serde(default)]
    desktop_tool: Option<bool>,
}
pub(super) fn handle_autostart_service(
    state: &mut DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let call = serde_json::from_slice::<Request>(&body);
    let version = call.as_ref().map_or(1, |call| call.version);
    let language = persistent_state(state).locale.language;
    let unavailable = |reason: Text| {
        DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: serde_json::to_vec(
            &serde_json::json!({"version":version,"result":"unavailable","reason":reason.render(language)}),
        )
        .unwrap(),
    }
    };
    let Ok(call) = call else {
        return unavailable(Text::InvalidRequest);
    };
    if descriptor
        || call.service != "autostart"
        || !matches!(call.version, 1..=3)
        || call.id.len() > 255
        || call.page >= entries::MAX_ENTRIES
        || (call.scan.is_some() && (call.version != 2 || call.operation != "scan-result"))
        || (call.entry.is_some()
            && (call.version != 3 || !matches!(call.operation.as_str(), "set" | "start" | "tools")))
        || (call.set.is_some() && (call.version != 3 || call.operation != "set-result"))
        || (call.desktop_tool.is_some() && (call.version != 3 || call.operation != "tools"))
        || (call.version == 3
            && !matches!(
                call.operation.as_str(),
                "query" | "set" | "set-result" | "start" | "tools"
            ))
    {
        return unavailable(Text::RequestUnsupported);
    }
    if !cfg!(test) && !runtime_enabled() {
        return unavailable(Text::RuntimeUnavailable);
    }
    if generation_state(state).autostart.session.is_empty() {
        update_generation_state(state, |g| {
            g.autostart.session = uuid::Uuid::new_v4().simple().to_string()
        });
    }
    expire_sets_at(state, startup_monotonic_micros());
    let mut action = DesktopAction::None;
    match call.operation.as_str() {
        "query" => {}
        "set-result" if call.version == 3 => {
            if call.page != 0 || !call.id.is_empty() || call.mode.is_some() {
                return unavailable(Text::ObserveSave);
            }
            let Some(reference) = call.set else {
                return unavailable(Text::NameSave);
            };
            let Some(completion) = generation_state(state)
                .autostart
                .sets
                .iter()
                .find(|record| record.completion.reference == reference)
                .map(|record| record.completion.clone())
            else {
                return unavailable(Text::SaveExpired);
            };
            return DesktopAction::AnswerDesktopServiceRequest {
                request,
                body: set_reply(&completion),
            };
        }
        "set" if call.version == 3 => {
            let (Some(entry), Some(mode)) = (call.entry, call.mode) else {
                return unavailable(Text::ChooseConfirmed);
            };
            if entry.id != call.id {
                return unavailable(Text::EntryChanged);
            }
            let completion =
                match admit_set_at(state, entry, mode, call.page, startup_monotonic_micros()) {
                    Ok(completion) => completion,
                    Err(reason) => return unavailable(reason),
                };
            return desktop_actions([
                DesktopAction::SavePersistentState {
                    request: Some(completion.reference.request),
                },
                DesktopAction::AnswerDesktopServiceRequest {
                    request,
                    body: set_reply(&completion),
                },
            ]);
        }
        "scan-result" if call.version == 2 => {
            if call.page != 0 || !call.id.is_empty() || call.mode.is_some() {
                return unavailable(Text::ObserveScan);
            }
            let Some(reference) = call.scan.filter(|reference| reference.serial != 0) else {
                return unavailable(Text::NameScan);
            };
            let Some(record) = generation_state(state)
                .autostart
                .scans
                .iter()
                .find(|record| record.reference == reference)
                .cloned()
            else {
                return unavailable(Text::ScanExpired);
            };
            return DesktopAction::AnswerDesktopServiceRequest {
                request,
                body: scan_reply(&record),
            };
        }
        "refresh" | "rescan" => {
            let reference = match begin_work(
                state,
                call.operation == "rescan",
                call.page,
                ScanPurpose::Foreground,
            ) {
                Ok(reference) => reference,
                Err(reason) => return unavailable(reason),
            };
            if call.version == 2 {
                let record = generation_state(state)
                    .autostart
                    .scans
                    .iter()
                    .find(|record| record.reference == reference)
                    .cloned()
                    .expect("admitted scan record");
                return DesktopAction::AnswerDesktopServiceRequest {
                    request,
                    body: scan_reply(&record),
                };
            }
        }
        "set" => {
            if matches!(
                state.display_change,
                DisplayChange::Pending { .. } | DisplayChange::Saving { .. }
            ) {
                return unavailable(Text::DisplayPending);
            }
            let Some(mode) = call.mode else {
                return unavailable(Text::ChooseMode);
            };
            if !generation_state(state)
                .autostart
                .rows
                .iter()
                .any(|r| r.entry.id == call.id)
            {
                return unavailable(Text::EntryRemoved);
            }
            if mode != StartupMode::Once
                && persistent_state(state).autostart.len() >= entries::MAX_ENTRIES
                && !persistent_state(state).autostart.contains_key(&call.id)
            {
                return unavailable(Text::TooManyChoices);
            }
            let mut preferences = owned_persistent_state(state);
            if mode == StartupMode::Once {
                preferences.autostart.remove(&call.id);
            } else {
                preferences.autostart.insert(call.id.clone(), mode);
            }
            if !persistent_state_fits(&preferences) {
                return unavailable(Text::SettingsFull);
            }
            let changed = *persistent_state(state) != preferences;
            write_persistent_state(state, preferences);
            update_generation_state(state, |g| {
                g.autostart.preferences_notice = Some(Text::Saving.english());
                g.autostart.preferences_notice_text = Some(Text::Saving);
                g.autostart.preferences_pending = true;
                g.autostart.latest_set = None;
            });
            if !changed {
                // An unchanged choice is also an explicit retry after a failed save.
                action = DesktopAction::SavePersistentState { request: None };
            }
        }
        "tools" => {
            // A mark is saved only against the entry incarnation its window
            // showed, as a startup choice is.
            let (Some(entry), Some(desktop_tool)) = (call.entry, call.desktop_tool) else {
                return unavailable(Text::ChooseConfirmed);
            };
            if entry.id != call.id || call.mode.is_some() {
                return unavailable(Text::RequestUnsupported);
            }
            if !entry_confirmed(&generation_state(state).autostart, &entry) {
                return unavailable(Text::EntryChanged);
            }
            let tools = &persistent_state(state).autostart_tools;
            if desktop_tool && !tools.contains_key(&call.id) && tools.len() >= entries::MAX_ENTRIES
            {
                return unavailable(Text::TooManyChoices);
            }
            let mut preferences = owned_persistent_state(state);
            let choice = preferences
                .autostart_tools
                .entry(call.id.clone())
                .or_default();
            choice.desktop_tool = desktop_tool;
            if choice.is_empty() {
                preferences.autostart_tools.remove(&call.id);
            }
            if !persistent_state_fits(&preferences) {
                return unavailable(Text::SettingsFull);
            }
            if *persistent_state(state) == preferences {
                // An unchanged mark is also an explicit retry after a failed save.
                action = DesktopAction::SavePersistentState { request: None };
            }
            write_persistent_state(state, preferences);
        }
        "start" => {
            // A confirmation launches only the entry incarnation its window
            // showed. A filename alone could name a replacement another
            // window's Rescan introduced, so an ID-only request never launches.
            let Some(entry) = call.entry.filter(|_| call.version == 3) else {
                return unavailable(Text::StartPageOutdated);
            };
            if entry.id != call.id || call.mode.is_some() {
                return unavailable(Text::RequestUnsupported);
            }
            if !entry_confirmed(&generation_state(state).autostart, &entry) {
                return unavailable(Text::StartEntryChanged);
            }
            if !generation_state(state)
                .autostart
                .rows
                .iter()
                .any(|r| r.entry.id == call.id && r.entry.reason.is_none())
            {
                return unavailable(Text::EntryIneligible);
            }
            action = start_entry(state, &call.id, true);
        }
        _ => return unavailable(Text::OperationUnsupported),
    }
    let mut view = serde_json::to_value(startup_view(state, call.page)).expect("startup view");
    view["version"] = serde_json::json!(call.version);
    view["result"] = serde_json::json!("autostart");
    let body = serde_json::to_vec(&view).expect("startup view reply");
    let answer = if body.len() > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
    {
        unavailable(Text::RequestViewTooLarge)
    } else {
        DesktopAction::AnswerDesktopServiceRequest { request, body }
    };
    desktop_actions([action, answer])
}

pub(super) fn validate_saved_autostart(p: &PersistentState) -> Result<()> {
    if p.autostart.len() > entries::MAX_ENTRIES
        || p.autostart_tools.len() > entries::MAX_ENTRIES
        || p.autostart_tools
            .keys()
            .any(|id| id.is_empty() || id.len() > 255 || id.chars().any(char::is_control))
    {
        bail!("startup state exceeds its bounds");
    }
    Ok(())
}

pub(super) fn validate_autostart(g: &GenerationState, p: &PersistentState) -> Result<()> {
    validate_saved_autostart(p)?;
    let s = &g.autostart;
    if s.scans.len() + s.sets.len() > MAX_STARTUP_RECORDS + 1
        || s.scans
            .iter()
            .filter(|record| record.state != StartupScanState::Pending)
            .count()
            + s.sets
                .iter()
                .filter(|record| record.completion.state != StartupSetState::Pending)
                .count()
            > MAX_STARTUP_RECORDS
        || s.scans
            .iter()
            .filter(|record| record.state == StartupScanState::Pending)
            .count()
            > 1
        || s.scans.iter().any(|record| !scan_record_fits(record))
        || s.scans.iter().enumerate().any(|(index, record)| {
            s.scans
                .iter()
                .skip(index + 1)
                .any(|other| other.reference == record.reference)
        })
        || s.sets
            .iter()
            .any(|record| !valid_set_record(record, &s.session))
        || s.sets.iter().enumerate().any(|(index, record)| {
            s.sets.iter().skip(index + 1).any(|other| {
                other.completion.reference.request == record.completion.reference.request
            })
        })
        || !startup_records_bytes(s).is_some_and(|bytes| bytes <= MAX_STARTUP_RETAINED_BYTES)
    {
        bail!("startup operation records exceed their ownership or byte bounds");
    }
    if s.entry_identities.len() > entries::MAX_ENTRIES
        || s.entry_identities.iter().any(|(id, entry)| {
            id.is_empty()
                || id.len() > 255
                || id.chars().any(char::is_control)
                || !entry.source.to_str().is_some_and(|path| {
                    !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control)
                })
        })
        || s.entry_identities
            .values()
            .enumerate()
            .any(|(index, entry)| {
                s.entry_identities
                    .values()
                    .skip(index + 1)
                    .any(|other| other.incarnation == entry.incarnation)
            })
        || (s.catalog_complete
            && (s.entry_identities.len() != s.rows.len()
                || s.rows
                    .iter()
                    .map(|row| &row.entry.id)
                    .collect::<BTreeSet<_>>()
                    .len()
                    != s.rows.len()
                || s.rows.iter().any(|row| {
                    !s.entry_identities
                        .get(&row.entry.id)
                        .is_some_and(|entry| entry.source == row.entry.path)
                })))
        || (s.preferences_pending
            && s.latest_set.is_some_and(|request| {
                !s.sets.iter().any(|record| {
                    record.completion.reference.request == request
                        && record.completion.state == StartupSetState::Pending
                })
            }))
    {
        bail!("startup entries or pending preference ownership are inconsistent");
    }
    if s.background_snapshot.as_ref().is_some_and(|records| {
        records.len() > MAX_BACKGROUND_PREFERENCES
            || records
                .iter()
                .any(|record| !record.enabled || record.validate().is_err())
            || records
                .iter()
                .map(|record| &record.principal)
                .collect::<BTreeSet<_>>()
                .len()
                != records.len()
    }) || s
        .attempts
        .iter()
        .any(|(key, attempt)| match (&attempt.report, &attempt.managed) {
            (Some(_), None) => false,
            (None, Some(managed)) => {
                managed.recipe.validate().is_err()
                    || key != &background_startup_key(&managed.recipe.application_id)
                    || !attempt.command.is_empty()
                    || attempt.dbus_name.is_some()
                    || managed.context == Some(0)
                    || !s
                        .background_snapshot
                        .iter()
                        .flatten()
                        .any(|record| record.recipe == managed.recipe)
            }
            _ => true,
        })
        || s.pending.iter().any(|key| {
            key.starts_with("registered/")
                && !s
                    .background_snapshot
                    .iter()
                    .flatten()
                    .any(|record| background_startup_key(&record.principal) == *key)
        })
    {
        bail!("managed startup records or attempt ownership are inconsistent");
    }
    let managed = s
        .attempts
        .values()
        .filter_map(|attempt| attempt.managed.as_ref())
        .collect::<Vec<_>>();
    if managed.iter().enumerate().any(|(index, attempt)| {
        managed.iter().skip(index + 1).any(|other| {
            attempt.token == other.token
                || (attempt.context.is_some() && attempt.context == other.context)
        })
    }) {
        bail!("managed startup attempts share a launch identity");
    }
    if s.launches > 1024
        || s.rows.len() > entries::MAX_ENTRIES
        || s.attempts.len() > entries::MAX_ENTRIES
        || s.pending.len() > entries::MAX_ENTRIES
        || s.entry_launches.len() > MAX_ENTRY_LAUNCHES
        || s.entry_launches.iter().any(|(context, id)| {
            *context == 0 || id.is_empty() || id.len() > 256 || id.chars().any(char::is_control)
        })
        || (!s.session.is_empty()
            && (s.session.len() != 32 || !s.session.bytes().all(|c| c.is_ascii_hexdigit())))
    {
        bail!("startup state exceeds its bounds");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestMonotonicClock {
        previous: Option<u64>,
        _thread: std::marker::PhantomData<Rc<()>>,
    }

    impl TestMonotonicClock {
        fn new(now: u64) -> Self {
            Self {
                previous: TEST_MONOTONIC_MICROS.with(|clock| clock.replace(Some(now))),
                _thread: std::marker::PhantomData,
            }
        }

        fn set(&self, now: u64) {
            TEST_MONOTONIC_MICROS.with(|clock| clock.set(Some(now)));
        }
    }

    impl Drop for TestMonotonicClock {
        fn drop(&mut self) {
            TEST_MONOTONIC_MICROS.with(|clock| clock.set(self.previous));
        }
    }

    #[test]
    fn terminal_start_keeps_literal_arguments_directory_and_exit_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let report = directory.path().join("report with ' quote");
        let mut entry = row("terminal.desktop", Presence::Absent).entry;
        entry.directory = Some(directory.path().into());
        entry.command = vec![
            "/bin/sh".into(),
            "-c".into(),
            "printf '%s' \"$1\" > argument; pwd > directory; test -z \"${XDG_ACTIVATION_TOKEN-}\" # atomic-write: exempt read after the shell exited"
                .into(),
            "fixture".into(),
            "$(false) 'quoted' \"literal\"".into(),
        ];
        let command = terminal_command(&entry, &report);
        assert!(std::process::Command::new(&command[0])
            .args(&command[1..])
            .env("XDG_ACTIVATION_TOKEN", "unrelated")
            .status()
            .unwrap()
            .success());
        assert_eq!(
            fs::read_to_string(directory.path().join("argument")).unwrap(),
            entry.command[4]
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("directory"))
                .unwrap()
                .trim(),
            directory.path().to_str().unwrap()
        );
        assert_eq!(fs::read_to_string(&report).unwrap(), "success");
        entry.directory = Some(directory.path().join("missing"));
        let command = terminal_command(&entry, &report);
        assert_eq!(
            std::process::Command::new(&command[0])
                .args(&command[1..])
                .status()
                .unwrap()
                .code(),
            Some(126)
        );
        assert_eq!(fs::read_to_string(report).unwrap(), "exit:126");
    }
    fn row(id: &str, presence: Presence) -> StartupRow {
        StartupRow {
            entry: StartupEntry {
                id: id.into(),
                name: id.into(),
                path: format!("/config/{id}").into(),
                command: vec!["/bin/true".into()],
                dbus_name: None,
                terminal: false,
                directory: None,
                reason: None,
                reason_text: None,
            },
            evidence: Evidence {
                presence,
                detail: "fixture evidence".into(),
                detail_text: None,
            },
            status: "fixture evidence".into(),
            status_text: None,
        }
    }
    fn scanned(rows: Vec<StartupRow>) -> ScanResult {
        ScanResult {
            rows: Some(rows),
            reports: BTreeMap::new(),
            error: None,
            error_text: None,
            complete: true,
        }
    }
    fn partially_scanned(rows: Vec<StartupRow>) -> ScanResult {
        ScanResult {
            complete: false,
            ..scanned(rows)
        }
    }
    #[test]
    fn separate_startup_executes_the_command_and_disables_native_cooperation() {
        for separate in [false, true] {
            let mut state = super::super::tests::desk_state();
            let mut entry = row("org.example.App.desktop", Presence::Absent);
            entry.entry.dbus_name = Some("org.example.App".to_owned());
            entry.entry.command = vec!["/usr/bin/example".to_owned(), "--profile=work".to_owned()];
            install_scan(&mut state, scanned(vec![entry.clone()]));
            update_persistent_state(&mut state, |p| {
                p.autostart.insert(
                    entry.entry.id.clone(),
                    if separate {
                        StartupMode::Separate
                    } else {
                        StartupMode::Once
                    },
                );
            });
            let DesktopAction::LaunchApplication {
                application_id,
                parameters,
                ..
            } = start_entry(&mut state, &entry.entry.id, true)
            else {
                panic!("a startup launch");
            };
            assert_eq!(application_id, AUTOSTART_APPLICATION_ID);
            let plan: serde_json::Value = serde_json::from_slice(&parameters["plan"]).unwrap();
            assert_eq!(plan["command"], serde_json::json!(entry.entry.command));
            assert_eq!(plan["dbus_name"].is_null(), separate);
            assert_eq!(
                parameters.get("cooperation").map(Vec::as_slice),
                separate.then_some(b"--cooperation=disabled".as_slice())
            );
            assert_eq!(
                parameters.get("cooperation_disabled").map(Vec::as_slice),
                separate.then_some(b"1".as_slice())
            );
            validate_launch_parameters(&autostart_application(), &parameters).unwrap();
        }
    }

    #[test]
    fn separate_terminal_startup_carries_disabled_environment_to_the_chosen_terminal() {
        let mut state = super::super::tests::desk_state();
        let mut terminal = super::super::tests::catalog_app("chosen-terminal", 800, 600);
        terminal.command_argv = true;
        let _catalog = super::super::tests::hold_catalog(vec![terminal.clone()]);
        let _preference = state_terminal_preference(&["seeddesk-chosen-terminal.desktop"]);
        let mut entry = row("org.example.App.desktop", Presence::Absent);
        entry.entry.terminal = true;
        entry.entry.dbus_name = Some("org.example.App".to_owned());
        install_scan(&mut state, scanned(vec![entry.clone()]));
        update_persistent_state(&mut state, |p| {
            p.autostart
                .insert(entry.entry.id.clone(), StartupMode::Separate);
        });
        let DesktopAction::LaunchApplication {
            application_id,
            parameters,
            ..
        } = start_entry(&mut state, &entry.entry.id, true)
        else {
            panic!("the selected terminal launch");
        };
        assert_eq!(application_id, terminal.id);
        assert_eq!(parameters["cooperation_disabled"], b"1");
        assert!(!parameters.contains_key("cooperation"));
        assert!(!parameters.contains_key("plan"));
        assert!(parameters.contains_key(REPOSITORY_APP_COMMAND_ARGV_PARAMETER));
        let spec = repository_program_spec(&terminal);
        assert_eq!(
            spec.environment[seeddesk_core::application_cooperation::DISABLED_ENVIRONMENT],
            ApplicationValue::OptionalLaunchParameter {
                name: "cooperation_disabled".to_owned(),
                prefix: String::new(),
                suffix: String::new(),
            }
        );
        validate_launch_parameters(&spec, &parameters).unwrap();
    }

    #[test]
    fn recovered_worker_never_replays_automatic_startup_and_keeps_manual_start() {
        let mut state = super::super::tests::desk_state();
        update_persistent_state(&mut state, |preferences| {
            preferences
                .autostart
                .insert("separate.desktop".into(), StartupMode::Separate);
        });
        // Failed-worker replacement supplies no private ledger, even when the
        // old launch is still alive. The entry point is the broker's explicit
        // recovery argument, not an inference from process observations.
        state.generation_state = PrivateState::default();
        let previous = APPEARANCE_RECOVERY.with(|recovering| recovering.replace(true));
        initialize_autostart_scans_on_restore(&mut state);
        APPEARANCE_RECOVERY.with(|recovering| recovering.set(previous));
        assert!(generation_state(&state).autostart.automatic_suppressed);
        install_scan(
            &mut state,
            scanned(vec![
                row("separate.desktop", Presence::Running),
                row("once.desktop", Presence::Absent),
            ]),
        );
        assert_eq!(generation_state(&state).autostart.rows.len(), 2);
        assert!(generation_state(&state).autostart.pending.is_empty());
        for id in ["separate.desktop", "once.desktop"] {
            assert!(matches!(
                start_entry(&mut state, id, false),
                DesktopAction::None
            ));
        }
        assert!(matches!(
            start_entry(&mut state, "separate.desktop", true),
            DesktopAction::LaunchApplication { .. }
        ));
        // A later successful reload or catalog refresh must not reopen the
        // continuing login's automatic admission.
        let DesktopResponse::Restored { state: restored } = handle_request(
            BrokerRequest::Restore {
                state,
                repository_catalog: None,
            },
            &desktop_policy(),
        ) else {
            panic!("the recovered startup policy must migrate");
        };
        let mut state = restored;
        install_scan(
            &mut state,
            scanned(vec![row("new.desktop", Presence::Absent)]),
        );
        assert!(generation_state(&state).autostart.pending.is_empty());
        assert!(matches!(
            start_entry(&mut state, "new.desktop", false),
            DesktopAction::None
        ));
        validate_autostart(&generation_state(&state), &persistent_state(&state)).unwrap();
    }

    #[test]
    fn autostart_policy_is_automatic_for_known_absence_and_conservative_for_unknown() {
        let mut state = super::super::tests::desk_state();
        update_persistent_state(&mut state, |p| {
            p.autostart
                .insert("separate.desktop".into(), StartupMode::Separate);
            p.autostart
                .insert("disabled.desktop".into(), StartupMode::Disabled);
        });
        install_scan(
            &mut state,
            scanned(vec![
                row("known.desktop", Presence::Absent),
                row("uncertain.desktop", Presence::Unknown),
                row("running.desktop", Presence::Running),
                row("separate.desktop", Presence::Running),
                row("disabled.desktop", Presence::Absent),
            ]),
        );
        assert_eq!(
            generation_state(&state).autostart.pending,
            VecDeque::from(["known.desktop".to_owned(), "separate.desktop".into()])
        );
        let action = start_entry(&mut state, "separate.desktop", false);
        assert!(matches!(
            action,
            DesktopAction::LaunchApplication {
                activation_source: LaunchActivationSource::Background,
                ..
            }
        ));
        let preferences = state.persistent_state.encode();
        let next: PersistentState = serde_json::from_value(preferences).unwrap();
        assert_eq!(next.autostart["separate.desktop"], StartupMode::Separate);
    }
    #[test]
    fn automatic_startup_reads_again_rather_than_deciding_on_incomplete_evidence() {
        let clock = TestMonotonicClock::new(5_000_000);
        let mut state = super::super::tests::desk_state();
        update_persistent_state(&mut state, |p| {
            p.autostart
                .insert("separate.desktop".into(), StartupMode::Separate);
        });
        // Verifies incomplete readings never close or trigger the once-per-session decision
        // regardless of reading count (64 iterations) while within the time-based patience window.
        for reading in 1..=64 {
            if reading == 64 {
                clock.set(
                    5_000_000 + u64::try_from(INCOMPLETE_EVIDENCE_PATIENCE.as_micros()).unwrap()
                        - 1,
                );
            }
            install_scan(
                &mut state,
                partially_scanned(vec![
                    row("known.desktop", Presence::Unknown),
                    row("separate.desktop", Presence::Unknown),
                ]),
            );
            let startup = &generation_state(&state).autostart;
            assert!(!startup.scanned, "reading {reading} closed the decision");
            assert!(startup.pending.is_empty(), "reading {reading} decided");
            assert_eq!(startup.incomplete_readings, reading);
            // The rows a person reads are still the latest ones.
            assert_eq!(startup.rows.len(), 2);
        }
        install_scan(
            &mut state,
            scanned(vec![
                row("known.desktop", Presence::Absent),
                row("separate.desktop", Presence::Running),
            ]),
        );
        let startup = &generation_state(&state).autostart;
        assert!(startup.scanned);
        assert_eq!(startup.incomplete_readings, 64);
        assert_eq!(
            startup.pending,
            VecDeque::from(["known.desktop".to_owned(), "separate.desktop".into()])
        );
        assert!(validate_autostart(&generation_state(&state), &persistent_state(&state)).is_ok());
    }
    #[test]
    fn automatic_startup_acts_conservatively_once_its_patience_is_spent() {
        let clock = TestMonotonicClock::new(5_000_000);
        let mut state = super::super::tests::desk_state();
        update_persistent_state(&mut state, |p| {
            p.autostart
                .insert("separate.desktop".into(), StartupMode::Separate);
        });
        // Evidence that never completes must not postpone startup forever.
        for reading in 0..3 {
            if reading == 2 {
                clock.set(
                    5_000_000 + u64::try_from(INCOMPLETE_EVIDENCE_PATIENCE.as_micros()).unwrap(),
                );
            }
            install_scan(
                &mut state,
                partially_scanned(vec![
                    row("known.desktop", Presence::Unknown),
                    row("separate.desktop", Presence::Unknown),
                ]),
            );
        }
        let startup = &generation_state(&state).autostart;
        assert!(startup.scanned);
        assert_eq!(startup.incomplete_readings, 2);
        // Conservative, exactly as before: only the explicitly separate entry.
        assert_eq!(
            startup.pending,
            VecDeque::from(["separate.desktop".to_owned()])
        );
        assert!(validate_autostart(&generation_state(&state), &persistent_state(&state)).is_ok());
    }
    #[test]
    fn autostart_shortcut_identity_belongs_to_each_entry_including_terminal_launches() {
        let mut seedterm = super::super::tests::catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
        seedterm.command_argv = true;
        let _catalog = super::super::tests::hold_catalog(vec![seedterm]);
        for terminal in [false, true] {
            let mut state = super::super::tests::desk_state();
            let mut first = row("org.example.First.desktop", Presence::Absent);
            first.entry.terminal = terminal;
            install_scan(
                &mut state,
                scanned(vec![
                    first,
                    row("org.example.Second.desktop", Presence::Absent),
                ]),
            );
            for id in ["org.example.First", "org.example.Second"] {
                let DesktopAction::LaunchApplication {
                    service_context, ..
                } = start_entry(&mut state, &format!("{id}.desktop"), true)
                else {
                    panic!("startup launch");
                };
                assert_eq!(
                    service_context
                        .get("desktop_application")
                        .map(String::as_str),
                    Some(id)
                );
            }
        }
    }
    #[test]
    fn autostart_attempts_survive_success_rejection_preview_and_rescan() {
        let mut state = super::super::tests::desk_state();
        update_generation_state(&mut state, |g| g.autostart.session = "a".repeat(32));
        install_scan(
            &mut state,
            scanned(vec![row("short.desktop", Presence::Absent)]),
        );
        assert!(matches!(
            start_entry(&mut state, "short.desktop", false),
            DesktopAction::LaunchApplication { .. }
        ));
        let saved = state.generation_state.encode();
        let mut completed = BTreeMap::new();
        completed.insert(
            "short.desktop".into(),
            ObservedStartupReport {
                report: generation_state(&state).autostart.attempts["short.desktop"]
                    .report
                    .clone()
                    .unwrap(),
                status: "Startup command finished successfully.".into(),
                status_text: None,
            },
        );
        install_scan(
            &mut state,
            ScanResult {
                rows: None,
                reports: completed,
                error: None,
                error_text: None,
                complete: true,
            },
        );
        // Successful migration and preview restoration use the same transaction.
        let restored = handle_request(
            BrokerRequest::Restore {
                state: state.clone(),
                repository_catalog: None,
            },
            &desktop_policy(),
        );
        let DesktopResponse::Restored { mut state } = restored else {
            panic!("startup state must migrate");
        };
        assert!(matches!(
            start_entry(&mut state, "short.desktop", false),
            DesktopAction::None
        ));
        let mut bad = state.clone();
        bad.generation_state
            .edit_json(|wire| wire["autostart"]["session"] = serde_json::json!("invalid"));
        assert!(matches!(
            handle_request(
                BrokerRequest::Restore {
                    state: bad,
                    repository_catalog: None
                },
                &desktop_policy()
            ),
            DesktopResponse::Rejected { .. }
        ));
        assert!(matches!(
            start_entry(&mut state, "short.desktop", false),
            DesktopAction::None
        ));
        install_scan(
            &mut state,
            scanned(vec![
                row("short.desktop", Presence::Absent),
                row("new.desktop", Presence::Absent),
            ]),
        );
        assert!(!generation_state(&state)
            .autostart
            .pending
            .contains(&"new.desktop".to_owned()));
        // An older preview preserves unknown top-level opaque state unchanged.
        let mut older = GenerationState::default();
        older
            .carried
            .insert("future_autostart".into(), saved["autostart"].clone());
        assert_eq!(
            serde_json::to_value(older).unwrap()["future_autostart"],
            saved["autostart"]
        );
        assert!(
            matches!(
                start_entry(&mut state, "short.desktop", true),
                DesktopAction::LaunchApplication { .. }
            ),
            "manual start is explicit even after success"
        );
    }
    #[test]
    fn autostart_control_saves_only_local_preferences_and_rejects_ineligible_starts() {
        let mut state = super::super::tests::desk_state();
        let mut hidden = row("hidden.desktop", Presence::Absent);
        hidden.entry.reason = Some("Hidden".into());
        install_scan(
            &mut state,
            scanned(vec![row("profile.desktop", Presence::Unknown), hidden]),
        );
        let request = serde_json::json!({"service":"autostart","version":1,"operation":"set","page":0,"id":"profile.desktop","mode":"separate"});
        let _ =
            handle_autostart_service(&mut state, 7, serde_json::to_vec(&request).unwrap(), false);
        assert_eq!(
            persistent_state(&state).autostart["profile.desktop"],
            StartupMode::Separate
        );
        assert!(generation_state(&state).autostart.attempts.is_empty());
        let request = serde_json::json!({"service":"autostart","version":1,"operation":"start","id":"hidden.desktop"});
        let action =
            handle_autostart_service(&mut state, 8, serde_json::to_vec(&request).unwrap(), false);
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action else {
            panic!("expected refusal");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["result"],
            "unavailable"
        );
    }

    #[test]
    fn autostart_preferences_receipts_survive_reload_ignore_stale_saves_and_allow_retry() {
        let mut state = super::super::tests::desk_state();
        install_scan(
            &mut state,
            scanned(vec![row("profile.desktop", Presence::Unknown)]),
        );
        let old = state.persistent_state.encode();
        let request = serde_json::to_vec(&serde_json::json!({"service":"autostart","version":1,"operation":"set","id":"profile.desktop","mode":"separate"})).unwrap();
        handle_autostart_service(&mut state, 7, request.clone(), false);
        let current = state.persistent_state.encode();
        // The save can finish after a successful generation replacement.
        state = serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
        assert!(generation_state(&state).autostart.preferences_pending);
        autostart_preferences_saved(&mut state, None, &old, None);
        assert!(generation_state(&state).autostart.preferences_pending);
        autostart_preferences_saved(
            &mut state,
            None,
            &current,
            Some("Check available disk space."),
        );
        let startup = generation_state(&state).autostart.clone();
        assert!(!startup.preferences_pending);
        assert!(startup
            .preferences_notice
            .unwrap()
            .contains("could not be saved"));
        let retry = handle_autostart_service(&mut state, 8, request, false);
        let DesktopAction::Batch { actions } = retry else {
            panic!("expected save and reply")
        };
        let retried = actions
            .iter()
            .any(|action| matches!(action, DesktopAction::SavePersistentState { request: None }));
        assert!(retried);
        autostart_preferences_saved(&mut state, None, &old, Some("An older write failed."));
        assert!(generation_state(&state).autostart.preferences_pending);
        autostart_preferences_saved(&mut state, None, &current, None);
        let startup = generation_state(&state).autostart.clone();
        assert!(!startup.preferences_pending);
        assert!(startup.preferences_notice.is_none());
        assert!(startup.attempts.is_empty());
    }
    struct ScanFixture;

    impl Drop for ScanFixture {
        fn drop(&mut self) {
            WORK.with(|work| work.borrow_mut().take());
            SCAN_SCOPE.with(|scope| scope.set(None));
            NEXT_SCAN.with(|next| next.set(0));
        }
    }

    fn scan_fixture() -> (ScanFixture, DesktopState) {
        let mut state = super::super::tests::desk_state();
        initialize_autostart_scans_on_restore(&mut state);
        (ScanFixture, state)
    }

    fn admitted(
        state: &mut DesktopState,
        full: bool,
        purpose: ScanPurpose,
    ) -> (StartupScanRef, mpsc::SyncSender<ScanResult>) {
        let (send, receive) = mpsc::sync_channel(1);
        let reference = admit_scan_using(state, full, 0, purpose, |_, _| receive).unwrap();
        (reference, send)
    }

    fn retained(state: &DesktopState, reference: StartupScanRef) -> StartupScanRecord {
        generation_state(state)
            .autostart
            .scans
            .iter()
            .find(|record| record.reference == reference)
            .unwrap()
            .clone()
    }

    fn observe_scan(state: &mut DesktopState, reference: StartupScanRef) -> serde_json::Value {
        let body = serde_json::to_vec(&serde_json::json!({
            "service":"autostart", "version":2, "operation":"scan-result", "scan":reference
        }))
        .unwrap();
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
            handle_autostart_service(state, 77, body, false)
        else {
            panic!("one read-only scan reply");
        };
        serde_json::from_slice(&body).unwrap()
    }

    #[test]
    fn requested_scan_replaces_only_bootstrap_and_keeps_initial_once_policy() {
        let (_fixture, mut state) = scan_fixture();
        update_persistent_state(&mut state, |p| {
            p.autostart
                .insert("separate.desktop".into(), StartupMode::Separate);
            p.autostart
                .insert("disabled.desktop".into(), StartupMode::Disabled);
        });
        let (bootstrap, old_send) = admitted(&mut state, true, ScanPurpose::Bootstrap);
        let joined = admit_scan_using(&mut state, true, 0, ScanPurpose::Bootstrap, |_, _| {
            panic!("an internal wake must not start a second worker")
        })
        .unwrap();
        assert_eq!(joined, bootstrap);
        let (send, receive) = mpsc::sync_channel(1);
        let requested =
            admit_scan_using(&mut state, false, 0, ScanPurpose::Foreground, |s, full| {
                assert!(!s.scanned);
                assert!(full, "initial Refresh still requires the catalog");
                receive
            })
            .unwrap();
        assert_ne!(requested, bootstrap);
        assert_eq!(retained(&state, bootstrap).state, StartupScanState::Failed);
        assert!(old_send
            .send(scanned(vec![row("old.desktop", Presence::Absent)]))
            .is_err());
        let refused = admit_scan_using(&mut state, true, 0, ScanPurpose::Foreground, |_, _| {
            panic!("foreground contention must refuse before starting work")
        });
        assert!(refused.is_err());
        assert!(!poll_scan(&mut state));
        send.send(scanned(vec![
            row("once.desktop", Presence::Absent),
            row("separate.desktop", Presence::Running),
            row("disabled.desktop", Presence::Absent),
            row("unknown.desktop", Presence::Unknown),
        ]))
        .unwrap();
        assert_eq!(retained(&state, requested).state, StartupScanState::Pending);
        assert!(!generation_state(&state).autostart.scanned);
        assert!(poll_scan(&mut state));
        assert_eq!(
            retained(&state, requested).state,
            StartupScanState::Succeeded
        );
        assert_eq!(
            generation_state(&state).autostart.pending,
            VecDeque::from(["once.desktop".to_owned(), "separate.desktop".into()])
        );
        assert!(matches!(
            start_entry(&mut state, "once.desktop", false),
            DesktopAction::LaunchApplication { .. }
        ));
        let previous = generation_state(&state).autostart.clone();
        let (next, send) = admitted(&mut state, true, ScanPurpose::Foreground);
        send.send(scanned(vec![
            row("once.desktop", Presence::Absent),
            row("new.desktop", Presence::Absent),
        ]))
        .unwrap();
        assert!(poll_scan(&mut state));
        let current = generation_state(&state).autostart.clone();
        assert_eq!(current.attempts, previous.attempts);
        assert_eq!(current.launches, previous.launches);
        assert_eq!(current.pending, previous.pending);
        assert!(!current.pending.contains(&"new.desktop".to_owned()));
        assert_eq!(retained(&state, next).state, StartupScanState::Succeeded);
    }

    #[test]
    fn a_terminal_scan_returns_its_accepted_view_not_a_later_cached_page() {
        let (_fixture, mut state) = scan_fixture();
        let (first, send) = admitted(&mut state, true, ScanPurpose::Foreground);
        send.send(scanned(vec![row("first.desktop", Presence::Absent)]))
            .unwrap();
        assert!(poll_scan(&mut state));
        let snapshot = retained(&state, first);
        let (second, send) = admitted(&mut state, true, ScanPurpose::Foreground);
        send.send(scanned(vec![row("second.desktop", Presence::Absent)]))
            .unwrap();
        assert!(poll_scan(&mut state));
        let answer = observe_scan(&mut state, first);
        let actual: StartupScanRecord = serde_json::from_value(answer["scan"].clone()).unwrap();
        assert_eq!(actual, snapshot);
        assert_eq!(actual.view.unwrap().rows[0].id, "first.desktop");
        assert_eq!(
            retained(&state, second).view.unwrap().rows[0].id,
            "second.desktop"
        );
        assert!(!install_owned_scan(
            &mut state,
            first,
            scanned(vec![row("stale.desktop", Presence::Absent)])
        ));
        assert_eq!(
            generation_state(&state).autostart.rows[0].entry.id,
            "second.desktop"
        );
        let foreign = StartupScanRef {
            scope: SurfaceIdentity::new(),
            ..first
        };
        assert_eq!(observe_scan(&mut state, foreign)["result"], "unavailable");
    }

    #[test]
    fn reports_from_an_older_manual_attempt_cannot_overwrite_the_current_attempt() {
        let (_fixture, mut state) = scan_fixture();
        install_scan(
            &mut state,
            scanned(vec![row("retry.desktop", Presence::Absent)]),
        );
        start_entry(&mut state, "retry.desktop", true);
        let old = generation_state(&state).autostart.attempts["retry.desktop"]
            .report
            .clone()
            .unwrap();
        let (reference, send) = admitted(&mut state, false, ScanPurpose::Foreground);
        start_entry(&mut state, "retry.desktop", true);
        let current = generation_state(&state).autostart.attempts["retry.desktop"]
            .report
            .clone()
            .unwrap();
        assert_ne!(old, current);
        let status = generation_state(&state).autostart.rows[0].status.clone();
        send.send(ScanResult {
            rows: None,
            reports: BTreeMap::from([(
                "retry.desktop".into(),
                ObservedStartupReport {
                    report: old,
                    status: "old attempt succeeded".into(),
                    status_text: None,
                },
            )]),
            error: None,
            error_text: None,
            complete: true,
        })
        .unwrap();
        assert!(poll_scan(&mut state));
        assert_eq!(generation_state(&state).autostart.rows[0].status, status);
        assert_eq!(
            retained(&state, reference).view.unwrap().rows[0].status,
            status
        );
    }

    #[test]
    fn restore_interrupts_owned_work_without_resetting_the_session_or_accepting_late_reply() {
        let (_fixture, mut state) = scan_fixture();
        install_scan(
            &mut state,
            scanned(vec![row("held.desktop", Presence::Absent)]),
        );
        start_entry(&mut state, "held.desktop", false);
        let previous = generation_state(&state).autostart.clone();
        let (old, send) = admitted(&mut state, false, ScanPurpose::Foreground);
        let mut rejected = state.clone();
        rejected
            .generation_state
            .edit_json(|wire| wire["autostart"]["session"] = serde_json::json!("invalid"));
        assert!(matches!(
            handle_request(
                BrokerRequest::Restore {
                    state: rejected,
                    repository_catalog: None,
                },
                &desktop_policy()
            ),
            DesktopResponse::Rejected { .. }
        ));
        assert_eq!(SCAN_SCOPE.with(Cell::get), Some(old.scope));
        assert_eq!(retained(&state, old).state, StartupScanState::Pending);
        // A replacement process has fresh process-local scan custody. An
        // ordinary Restore in this same process is covered separately below.
        WORK.with(|work| work.borrow_mut().take());
        SCAN_SCOPE.with(|scope| scope.set(None));
        NEXT_SCAN.with(|next| next.set(0));
        let DesktopResponse::Restored { state: restored } = handle_request(
            BrokerRequest::Restore {
                state,
                repository_catalog: None,
            },
            &desktop_policy(),
        ) else {
            panic!("a valid generation restore")
        };
        state = restored;
        assert!(send.send(scanned(Vec::new())).is_err());
        assert_eq!(retained(&state, old).state, StartupScanState::Failed);
        assert!(!install_owned_scan(&mut state, old, scanned(Vec::new())));
        let current = generation_state(&state).autostart.clone();
        assert_eq!(current.session, previous.session);
        assert_eq!(current.attempts, previous.attempts);
        assert_eq!(current.pending, previous.pending);
        assert_eq!(current.launches, previous.launches);
        let (new, send) = admitted(&mut state, false, ScanPurpose::Foreground);
        assert_ne!(new.scope, old.scope);
        assert_eq!(new.serial, 1);
        drop(send);
        assert!(poll_scan(&mut state));
        assert_eq!(retained(&state, new).state, StartupScanState::Failed);
        assert!(retained(&state, new).error.unwrap().contains("stopped"));
    }

    #[test]
    fn same_worker_restore_preserves_pending_scan_and_its_exact_accepted_view() {
        let (_fixture, mut state) = scan_fixture();
        let (reference, send) = admitted(&mut state, true, ScanPurpose::Foreground);
        let before = retained(&state, reference);
        // App mapping and output/catalog reconciliation use this actual
        // Restore path without replacing the generation process. Round-trip
        // the state as the broker does while the actual channel is pending.
        let carried: DesktopState =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        let DesktopResponse::Restored { state: restored } = handle_request(
            BrokerRequest::Restore {
                state: carried,
                repository_catalog: None,
            },
            &desktop_policy(),
        ) else {
            panic!("same-worker reconciliation must restore")
        };
        state = restored;
        assert_eq!(SCAN_SCOPE.with(Cell::get), Some(reference.scope));
        assert_eq!(NEXT_SCAN.with(Cell::get), reference.serial);
        assert_eq!(retained(&state, reference), before);
        assert!(!poll_scan(&mut state));
        send.send(scanned(vec![row(
            "first-visible.desktop",
            Presence::Absent,
        )]))
        .unwrap();
        assert!(poll_scan(&mut state));
        let answer = observe_scan(&mut state, reference);
        let completed: StartupScanRecord = serde_json::from_value(answer["scan"].clone()).unwrap();
        assert_eq!(completed.reference, reference);
        assert_eq!(completed.state, StartupScanState::Succeeded);
        let view = completed.view.as_ref().unwrap();
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].id, "first-visible.desktop");
        assert_eq!(
            generation_state(&state).autostart.pending,
            VecDeque::from(["first-visible.desktop".to_owned()])
        );
        let DesktopResponse::Restored { state: restored } = handle_request(
            BrokerRequest::Restore {
                state,
                repository_catalog: None,
            },
            &desktop_policy(),
        ) else {
            panic!("completed same-worker reconciliation must restore")
        };
        state = restored;
        assert_eq!(retained(&state, reference), completed);
        let (next, send) = admitted(&mut state, false, ScanPurpose::Foreground);
        assert_eq!(next.scope, reference.scope);
        assert_eq!(next.serial, reference.serial + 1);
        drop(send);
        assert!(poll_scan(&mut state));
    }

    #[test]
    fn admission_and_accepted_results_enforce_encoded_storage_and_reply_bounds() {
        let (_fixture, mut state) = scan_fixture();
        let (huge, send) = admitted(&mut state, true, ScanPurpose::Foreground);
        let rows = (0..PAGE_SIZE)
            .map(|index| {
                let mut row = row(&format!("{index}.desktop"), Presence::Unknown);
                // Each field is individually valid; JSON escaping exceeds the envelope.
                row.status = "\u{0001}".repeat(4096);
                row.evidence.detail = "\u{0002}".repeat(4096);
                row
            })
            .collect();
        send.send(scanned(rows)).unwrap();
        assert!(poll_scan(&mut state));
        let failed = retained(&state, huge);
        assert_eq!(failed.state, StartupScanState::Failed);
        assert!(failed.view.is_none());
        assert!(scan_reply(&failed).len() < MAX_STARTUP_RECORD_BYTES);
        validate_autostart(&generation_state(&state), &persistent_state(&state)).unwrap();
        for _ in 0..12 {
            let (reference, send) = admitted(&mut state, true, ScanPurpose::Foreground);
            let rows = (0..6)
                .map(|index| {
                    let mut item = row(&format!("bounded-{index}.desktop"), Presence::Unknown);
                    item.status = "x".repeat(4000);
                    item.evidence.detail = "y".repeat(4000);
                    item
                })
                .collect();
            send.send(scanned(rows)).unwrap();
            assert!(poll_scan(&mut state));
            assert_eq!(
                retained(&state, reference).state,
                StartupScanState::Succeeded
            );
            validate_autostart(&generation_state(&state), &persistent_state(&state)).unwrap();
            let retained = serde_json::to_vec(&generation_state(&state).autostart.scans).unwrap();
            assert!(retained.len() <= MAX_STARTUP_RETAINED_BYTES);
        }
        assert_eq!(observe_scan(&mut state, huge)["result"], "unavailable");
        NEXT_SCAN.with(|next| next.set(u64::MAX));
        let refused = admit_scan_using(&mut state, true, 0, ScanPurpose::Foreground, |_, _| {
            panic!("identity exhaustion must refuse before the constructor")
        });
        assert!(refused.is_err());
    }
    fn saving_state() -> DesktopState {
        let mut state = super::super::tests::desk_state();
        update_generation_state(&mut state, |g| g.autostart.session = "a".repeat(32));
        install_scan(
            &mut state,
            scanned(vec![row("save.desktop", Presence::Unknown)]),
        );
        state
    }

    fn saving_entry(state: &DesktopState) -> StartupEntryRef {
        StartupEntryRef {
            id: "save.desktop".into(),
            incarnation: generation_state(state).autostart.entry_identities["save.desktop"]
                .incarnation,
        }
    }

    fn saving_record(state: &DesktopState, request: PersistentWriteId) -> StartupSetRecord {
        generation_state(state)
            .autostart
            .sets
            .iter()
            .find(|record| record.completion.reference.request == request)
            .unwrap()
            .clone()
    }

    fn request_start(
        state: &mut DesktopState,
        version: u32,
        entry: Option<&StartupEntryRef>,
    ) -> DesktopAction {
        let mut call = serde_json::json!({
            "service":"autostart", "version":version, "operation":"start", "id":"save.desktop"
        });
        if let Some(entry) = entry {
            call["entry"] = serde_json::to_value(entry).unwrap();
        }
        handle_autostart_service(state, 91, serde_json::to_vec(&call).unwrap(), false)
    }

    fn refused_start(
        state: &mut DesktopState,
        version: u32,
        entry: Option<&StartupEntryRef>,
    ) -> serde_json::Value {
        let before = generation_state(state).autostart.clone();
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
            request_start(state, version, entry)
        else {
            panic!("a refused Start must emit no launch action");
        };
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["result"], "unavailable");
        assert_eq!(generation_state(state).autostart, before);
        reply
    }

    #[test]
    fn manual_start_requires_the_reviewed_incarnation_and_rejects_legacy_requests() {
        let mut state = saving_state();
        let original = saving_entry(&state);
        for version in [1, 2, 3] {
            let reply = refused_start(&mut state, version, None);
            assert_eq!(reply["reason"], Text::StartPageOutdated.english());
        }
        let mut replacement = row("save.desktop", Presence::Unknown);
        replacement.entry.path = "/user/override/save.desktop".into();
        replacement.entry.command = vec!["/bin/false".into()];
        install_scan(&mut state, scanned(vec![replacement.clone()]));
        let current = saving_entry(&state);
        assert_ne!(current, original);
        assert_eq!(
            refused_start(&mut state, 3, Some(&original))["reason"],
            Text::StartEntryChanged.english()
        );
        // Even a known incarnation is unconfirmed while catalog precedence is
        // incomplete, or when the current row no longer has its known source.
        install_scan(
            &mut state,
            ScanResult {
                error: Some("partial catalogue".into()),
                ..scanned(vec![replacement.clone()])
            },
        );
        refused_start(&mut state, 3, Some(&current));
        install_scan(&mut state, scanned(vec![replacement.clone()]));
        assert_eq!(saving_entry(&state), current);
        update_generation_state(&mut state, |g| {
            Rc::make_mut(&mut g.autostart.rows)[0].entry.path =
                "/unconfirmed/source/save.desktop".into()
        });
        refused_start(&mut state, 3, Some(&current));
        install_scan(&mut state, scanned(Vec::new()));
        install_scan(&mut state, scanned(vec![replacement]));
        assert_ne!(saving_entry(&state), current);
        refused_start(&mut state, 3, Some(&current));
        assert!(generation_state(&state).autostart.attempts.is_empty());
        assert_eq!(generation_state(&state).autostart.launches, 0);
    }

    #[test]
    fn manual_start_keeps_same_path_edits_disabled_choices_and_repeated_launches() {
        let mut state = saving_state();
        let reviewed = saving_entry(&state);
        update_persistent_state(&mut state, |p| {
            p.autostart
                .insert(reviewed.id.clone(), StartupMode::Disabled);
        });
        let mut edited = row("save.desktop", Presence::Unknown);
        edited.entry.command = vec!["/bin/false".into(), "--edited".into()];
        install_scan(&mut state, scanned(vec![edited.clone()]));
        assert_eq!(saving_entry(&state), reviewed);
        for launch in 1..=2 {
            let DesktopAction::Batch { actions } = request_start(&mut state, 3, Some(&reviewed))
            else {
                panic!("an explicit additional Start must launch and answer");
            };
            let parameters = actions
                .iter()
                .find_map(|action| match action {
                    DesktopAction::LaunchApplication { parameters, .. } => Some(parameters),
                    _ => None,
                })
                .expect("manual launch");
            let plan: serde_json::Value = serde_json::from_slice(&parameters["plan"]).unwrap();
            assert_eq!(plan["command"], serde_json::json!(edited.entry.command));
            let reply = actions
                .iter()
                .find_map(|action| match action {
                    DesktopAction::AnswerDesktopServiceRequest { body, .. } => Some(body),
                    _ => None,
                })
                .expect("Start view");
            let reply: serde_json::Value = serde_json::from_slice(reply).unwrap();
            assert_eq!(reply["version"], 3);
            assert_eq!(reply["result"], "autostart");
            assert_eq!(generation_state(&state).autostart.launches, launch);
        }
        assert_eq!(
            persistent_state(&state).autostart[&reviewed.id],
            StartupMode::Disabled
        );
        assert_eq!(generation_state(&state).autostart.attempts.len(), 1);
    }

    #[test]
    fn complete_catalog_identity_survives_edits_partial_reads_and_reload_but_not_replacement() {
        let mut state = saving_state();
        let original = saving_entry(&state);
        let mut edited = row("save.desktop", Presence::Running);
        edited.entry.name = "Renamed application".into();
        edited.entry.command = vec!["/bin/false".into()];
        install_scan(&mut state, scanned(vec![edited.clone()]));
        assert_eq!(saving_entry(&state), original);
        install_scan(
            &mut state,
            ScanResult {
                rows: Some(Vec::new()),
                reports: BTreeMap::new(),
                error: Some("partial catalogue".into()),
                error_text: None,
                complete: true,
            },
        );
        assert!(!generation_state(&state).autostart.catalog_complete);
        assert_eq!(saving_entry(&state), original);
        let before = state.clone();
        assert!(admit_set_at(
            &mut state,
            original.clone(),
            StartupMode::Disabled,
            0,
            Ok(10),
        )
        .is_err());
        assert_eq!(state, before);
        install_scan(&mut state, scanned(vec![edited.clone()]));
        assert_eq!(saving_entry(&state), original);
        let DesktopResponse::Restored {
            state: mut restored,
        } = handle_request(
            BrokerRequest::Restore {
                state: state.clone(),
                repository_catalog: None,
            },
            &desktop_policy(),
        )
        else {
            panic!("the confirmed catalog must migrate")
        };
        assert_eq!(saving_entry(&restored), original);
        edited.entry.path = "/another/source/save.desktop".into();
        install_scan(&mut restored, scanned(vec![edited.clone()]));
        let replacement = saving_entry(&restored);
        assert_ne!(replacement, original);
        install_scan(&mut restored, scanned(Vec::new()));
        install_scan(&mut restored, scanned(vec![edited]));
        assert_ne!(saving_entry(&restored), replacement);
    }

    #[test]
    fn duplicate_catalog_rows_refuse_set_without_retiring_last_complete_identity() {
        let mut state = saving_state();
        let original = saving_entry(&state);
        install_scan(
            &mut state,
            scanned(vec![row("save.desktop", Presence::Unknown); 2]),
        );
        assert!(!generation_state(&state).autostart.catalog_complete);
        assert_eq!(saving_entry(&state), original);
        let before = state.clone();
        assert!(admit_set_at(&mut state, original, StartupMode::Separate, 0, Ok(10)).is_err());
        assert_eq!(state, before);
        assert!(startup_view(&state, 0)
            .rows
            .iter()
            .all(|row| row.incarnation.is_none()));
    }

    #[test]
    fn exact_tag_and_whole_requested_json_settle_only_the_owned_save_after_restore() {
        let mut state = saving_state();
        let entry = saving_entry(&state);
        let completion =
            admit_set_at(&mut state, entry, StartupMode::Separate, 0, Ok(100)).unwrap();
        let tag = completion.reference.request;
        let record = saving_record(&state, tag);
        assert_eq!(record.completion.state, StartupSetState::Pending);
        let DesktopResponse::Restored {
            state: mut restored,
        } = handle_request(
            BrokerRequest::Restore {
                state: state.clone(),
                repository_catalog: None,
            },
            &desktop_policy(),
        )
        else {
            panic!("an admitted save must migrate")
        };
        assert_eq!(saving_record(&restored, tag), record);
        let mut replacement = row("save.desktop", Presence::Unknown);
        replacement.entry.path = "/new/source/save.desktop".into();
        install_scan(&mut restored, scanned(vec![replacement]));
        assert_ne!(saving_entry(&restored), record.completion.entry);
        assert_eq!(saving_record(&restored, tag), record);
        preferences_saved_at(&mut restored, None, &record.expected, None, Ok(101));
        preferences_saved_at(
            &mut restored,
            Some(PersistentWriteId::allocate()),
            &record.expected,
            None,
            Ok(101),
        );
        let mut wrong = record.expected.clone();
        wrong["unrelated_setting"] = serde_json::json!(true);
        preferences_saved_at(&mut restored, Some(tag), &wrong, None, Ok(101));
        assert_eq!(saving_record(&restored, tag), record);
        preferences_saved_at(&mut restored, Some(tag), &record.expected, None, Ok(101));
        let completed = saving_record(&restored, tag);
        assert_eq!(completed.completion.state, StartupSetState::Succeeded);
        assert!(!generation_state(&restored).autostart.preferences_pending);
        assert_eq!(completed.expires_micros, record.expires_micros);
        preferences_saved_at(
            &mut restored,
            Some(tag),
            &record.expected,
            Some("late conflicting result"),
            Ok(102),
        );
        assert_eq!(saving_record(&restored, tag), completed);
        validate_autostart(&generation_state(&restored), &persistent_state(&restored)).unwrap();
    }

    #[test]
    fn overlapping_aba_saves_keep_exact_results_and_only_latest_notice_ownership() {
        let mut state = saving_state();
        let entry = saving_entry(&state);
        let mut requests = Vec::new();
        for mode in [
            StartupMode::Separate,
            StartupMode::Disabled,
            StartupMode::Separate,
        ] {
            let completion = admit_set_at(&mut state, entry.clone(), mode, 0, Ok(100)).unwrap();
            requests.push(saving_record(&state, completion.reference.request));
        }
        assert_eq!(requests[0].expected, requests[2].expected);
        assert_ne!(
            requests[0].completion.reference,
            requests[2].completion.reference
        );
        let latest = requests[2].completion.reference.request;
        for record in &requests[..2] {
            preferences_saved_at(
                &mut state,
                Some(record.completion.reference.request),
                &record.expected,
                None,
                Ok(101),
            );
            assert!(generation_state(&state).autostart.preferences_pending);
            assert_eq!(
                saving_record(&state, latest).completion.state,
                StartupSetState::Pending
            );
        }
        let current = &requests[2];
        preferences_saved_at(
            &mut state,
            Some(latest),
            &current.expected,
            Some("disk full"),
            Ok(101),
        );
        assert_eq!(
            saving_record(&state, latest).completion.state,
            StartupSetState::Failed
        );
        assert!(generation_state(&state)
            .autostart
            .preferences_notice
            .as_deref()
            .unwrap()
            .contains("could not be saved"));
        let retry = admit_set_at(&mut state, entry, StartupMode::Separate, 0, Ok(102)).unwrap();
        assert_ne!(retry.reference, current.completion.reference);
        preferences_saved_at(&mut state, Some(latest), &current.expected, None, Ok(103));
        assert!(generation_state(&state).autostart.preferences_pending);
        let retry_record = saving_record(&state, retry.reference.request);
        preferences_saved_at(
            &mut state,
            Some(retry.reference.request),
            &retry_record.expected,
            None,
            Ok(103),
        );
        assert!(!generation_state(&state).autostart.preferences_pending);
    }

    #[test]
    fn save_deadline_and_clock_loss_become_unconfirmed_without_replay_or_state_rollback() {
        for expiry in [
            Ok(100 + SET_PATIENCE_MICROS),
            Ok(99),
            Err(Text::ClockUnreadable),
        ] {
            let mut state = saving_state();
            let entry = saving_entry(&state);
            let completion =
                admit_set_at(&mut state, entry, StartupMode::Disabled, 0, Ok(100)).unwrap();
            let tag = completion.reference.request;
            let requested = state.persistent_state.encode();
            expire_sets_at(&mut state, expiry);
            let ended = saving_record(&state, tag);
            assert_eq!(ended.completion.state, StartupSetState::Unconfirmed);
            assert_eq!(state.persistent_state, requested);
            assert!(!generation_state(&state).autostart.preferences_pending);
            preferences_saved_at(&mut state, Some(tag), &requested, None, Ok(101));
            assert_eq!(saving_record(&state, tag), ended);
            assert_eq!(generation_state(&state).autostart.sets.len(), 1);
        }
    }

    #[test]
    fn save_capacity_clock_and_malformed_restore_refuse_before_preference_mutation() {
        let mut state = saving_state();
        let entry = saving_entry(&state);
        for clock in [Err(Text::ClockUnreadable), Ok(u64::MAX)] {
            let before = state.clone();
            assert!(
                admit_set_at(&mut state, entry.clone(), StartupMode::Disabled, 0, clock,).is_err()
            );
            assert_eq!(state, before);
        }
        let mut refused = false;
        for _ in 0..=MAX_STARTUP_RECORDS + 1 {
            let before = state.clone();
            if admit_set_at(&mut state, entry.clone(), StartupMode::Separate, 0, Ok(100)).is_err() {
                assert_eq!(state, before);
                refused = true;
                break;
            }
            assert!(generation_state(&state).autostart.sets.len() <= MAX_STARTUP_RECORDS + 1);
        }
        assert!(
            refused,
            "the bounded pending result custody must eventually refuse"
        );
        validate_autostart(&generation_state(&state), &persistent_state(&state)).unwrap();
        let before = state.clone();
        let mut malformed = state.clone();
        update_generation_state(&mut malformed, |g| g.autostart.sets[0].expires_micros += 1);
        assert!(matches!(
            handle_request(
                BrokerRequest::Restore {
                    state: malformed,
                    repository_catalog: None,
                },
                &desktop_policy(),
            ),
            DesktopResponse::Rejected { .. }
        ));
        assert_eq!(state, before);
    }

    #[test]
    fn modern_set_dispatches_one_tagged_save_even_for_an_unchanged_explicit_retry() {
        let clock = TestMonotonicClock::new(100);
        let mut state = saving_state();
        let entry = saving_entry(&state);
        let body = serde_json::to_vec(&serde_json::json!({
            "service":"autostart", "version":3, "operation":"set", "page":0,
            "id":entry.id, "entry":entry, "mode":"separate",
        }))
        .unwrap();
        let mut tags = Vec::new();
        for request in [71, 72] {
            let previous = state.persistent_state.encode();
            let DesktopAction::Batch { actions } =
                handle_autostart_service(&mut state, request, body.clone(), false)
            else {
                panic!("one tagged save and its pending admission")
            };
            assert_eq!(actions.len(), 2);
            let DesktopAction::SavePersistentState { request: Some(tag) } = actions[0] else {
                panic!("the accepted preference operation must tag its write")
            };
            let DesktopAction::AnswerDesktopServiceRequest {
                request: reply,
                body,
            } = &actions[1]
            else {
                panic!("the service answer must retain the same admission")
            };
            assert_eq!(*reply, request);
            let answer: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(answer["version"], 3);
            assert_eq!(answer["set"]["state"], "pending");
            assert_eq!(
                answer["set"]["reference"]["request"],
                serde_json::to_value(tag).unwrap()
            );
            let record = saving_record(&state, tag);
            assert_eq!(record.expected, state.persistent_state);
            if request == 72 {
                assert_eq!(state.persistent_state, previous);
            }
            tags.push(tag);
        }
        assert_ne!(tags[0], tags[1]);
        let first = saving_record(&state, tags[0]);
        let snapshot = state.persistent_state.encode();
        let read = serde_json::to_vec(&serde_json::json!({
            "service":"autostart", "version":3, "operation":"set-result",
            "set":first.completion.reference,
        }))
        .unwrap();
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
            handle_autostart_service(&mut state, 73, read, false)
        else {
            panic!("observing a save must never dispatch a write")
        };
        let answer: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(answer["set"]["state"], "pending");
        assert_eq!(state.persistent_state, snapshot);
        let DesktopResponse::Updated { state, .. } = handle_request(
            BrokerRequest::Event {
                state,
                event: DesktopEvent::PersistentStateSaved {
                    request: Some(tags[0]),
                    state: first.expected,
                    error: None,
                },
            },
            &desktop_policy(),
        ) else {
            panic!("the actual writer event must reach the tagged save consumer")
        };
        assert_eq!(
            saving_record(&state, tags[0]).completion.state,
            StartupSetState::Succeeded
        );
        assert_eq!(
            saving_record(&state, tags[1]).completion.state,
            StartupSetState::Pending
        );
        assert_eq!(state.persistent_state, snapshot);
        // The same real service/runtime path must refuse a successful writer
        // result that arrives at the original deadline. No scheduler delay
        // supplies either this expiry or the earlier on-time completion.
        clock.set(100 + SET_PATIENCE_MICROS);
        let second = saving_record(&state, tags[1]);
        let DesktopResponse::Updated { state, .. } = handle_request(
            BrokerRequest::Event {
                state,
                event: DesktopEvent::PersistentStateSaved {
                    request: Some(tags[1]),
                    state: second.expected,
                    error: None,
                },
            },
            &desktop_policy(),
        ) else {
            panic!("the actual late writer event must retain an unconfirmed result")
        };
        assert_eq!(
            saving_record(&state, tags[0]).completion.state,
            StartupSetState::Succeeded
        );
        assert_eq!(
            saving_record(&state, tags[1]).completion.state,
            StartupSetState::Unconfirmed
        );
        assert_eq!(state.persistent_state, snapshot);
    }

    #[test]
    fn a_reserved_scan_and_save_share_capacity_and_an_oversized_terminal_view_stays_bounded() {
        let (_fixture, mut state) = scan_fixture();
        update_generation_state(&mut state, |g| g.autostart.session = "a".repeat(32));
        install_scan(
            &mut state,
            scanned(vec![row("save.desktop", Presence::Unknown)]),
        );
        let entry = saving_entry(&state);
        let saved = admit_set_at(&mut state, entry, StartupMode::Separate, 0, Ok(100)).unwrap();
        let record = saving_record(&state, saved.reference.request);
        let (scan, sender) = admitted(&mut state, true, ScanPurpose::Foreground);
        assert!(
            startup_records_bytes(&generation_state(&state).autostart).unwrap()
                <= MAX_STARTUP_RETAINED_BYTES
        );
        let mut rows = Vec::new();
        for index in 0..PAGE_SIZE {
            let mut row = row(&format!("entry-{index}.desktop"), Presence::Unknown);
            row.status = "s".repeat(4096);
            row.evidence.detail = "d".repeat(4096);
            rows.push(row);
        }
        sender.send(scanned(rows)).unwrap();
        assert!(poll_scan(&mut state));
        assert_eq!(retained(&state, scan).state, StartupScanState::Failed);
        preferences_saved_at(
            &mut state,
            Some(saved.reference.request),
            &record.expected,
            None,
            Ok(101),
        );
        let ended = saving_record(&state, saved.reference.request);
        assert_eq!(ended.completion.state, StartupSetState::Unconfirmed);
        assert!(ended.completion.view.is_none());
        assert!(ended.completion.error.is_some());
        assert_eq!(ended.expected, record.expected);
        assert!(
            set_reply(&ended.completion).len()
                <= seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
        );
        validate_autostart(&generation_state(&state), &persistent_state(&state)).unwrap();
    }

    #[test]
    fn delayed_save_or_scan_completion_keeps_its_result_when_terminal_history_is_full() {
        for late_scan in [false, true] {
            let (_fixture, mut state) = scan_fixture();
            update_generation_state(&mut state, |g| g.autostart.session = "a".repeat(32));
            install_scan(
                &mut state,
                scanned(vec![row("save.desktop", Presence::Unknown)]),
            );
            let entry = saving_entry(&state);
            let pending_save = if late_scan {
                None
            } else {
                let admitted =
                    admit_set_at(&mut state, entry.clone(), StartupMode::Separate, 0, Ok(100))
                        .unwrap();
                Some(saving_record(&state, admitted.reference.request))
            };
            let pending_scan =
                late_scan.then(|| admitted(&mut state, true, ScanPurpose::Foreground));
            let mut completed = Vec::new();
            for _ in 0..MAX_STARTUP_RECORDS {
                let admitted =
                    admit_set_at(&mut state, entry.clone(), StartupMode::Separate, 0, Ok(100))
                        .unwrap();
                let tag = admitted.reference.request;
                let expected = saving_record(&state, tag).expected;
                preferences_saved_at(&mut state, Some(tag), &expected, None, Ok(101));
                completed.push(tag);
            }
            let startup = generation_state(&state).autostart.clone();
            assert_eq!(
                startup.scans.len() + startup.sets.len(),
                MAX_STARTUP_RECORDS + 1
            );
            if let Some(record) = pending_save {
                let tag = record.completion.reference.request;
                preferences_saved_at(&mut state, Some(tag), &record.expected, None, Ok(102));
                assert_eq!(
                    saving_record(&state, tag).completion.state,
                    StartupSetState::Succeeded
                );
            }
            if let Some((reference, sender)) = pending_scan {
                sender
                    .send(scanned(vec![row("save.desktop", Presence::Unknown)]))
                    .unwrap();
                assert!(poll_scan(&mut state));
                assert_eq!(
                    retained(&state, reference).state,
                    StartupScanState::Succeeded
                );
            }
            let startup = generation_state(&state).autostart.clone();
            assert_eq!(
                startup.scans.len() + startup.sets.len(),
                MAX_STARTUP_RECORDS
            );
            assert!(!startup
                .sets
                .iter()
                .any(|record| record.completion.reference.request == completed[0]));
            validate_autostart(&generation_state(&state), &persistent_state(&state)).unwrap();
        }
    }
}

#[cfg(test)]
#[path = "autostart_localization_tests.rs"]
mod localization_tests;

#[cfg(test)]
#[path = "autostart_background_tests.rs"]
mod background_tests;

#[cfg(test)]
#[path = "autostart_tools_tests.rs"]
mod tools_tests;
