use super::*;

use seeddesk_core::desktop_protocol::{
    validate_clipboard_history_policy, ClipboardHistoryEntry, ClipboardHistoryFailureKind,
    ClipboardHistoryForget, ClipboardHistoryKind, ClipboardHistoryPolicy,
    MAX_CLIPBOARD_HISTORY_ENTRIES, MAX_CLIPBOARD_HISTORY_EXCLUSIONS,
    MAX_CLIPBOARD_HISTORY_IDENTITY_LENGTH,
};

// The broker stores clipboard copies (refusing secret, password-field, or lock-screen copies); this
// generation only sets retention count and excluded programs, draws the menu, and receives Settings
// updates over the ordinary application-service relay (like Super+Escape).

pub(super) const CLIPBOARD_HISTORY_SERVICE: &str = "clipboard_history";

pub(super) const CLIPBOARD_HISTORY_SERVICE_VERSION: u32 = 1;

pub(super) const DEFAULT_CLIPBOARD_HISTORY_KEEP: u32 = 100;

/// Managers that do not mark copies secret; broker matches whole identities case-insensitively.
pub(super) const BUILT_IN_NEVER_REMEMBER: &[&str] = &[
    "org.keepassxc.KeePassXC",
    "keepassxc",
    "KeePass2",
    "Bitwarden",
    "com.bitwarden.desktop",
    "1Password",
    "Proton Pass",
    "proton-pass",
    "me.proton.Pass",
    "org.gnome.World.Secrets",
    "secrets",
    "org.gnome.seahorse.Application",
    "seahorse",
    "org.kde.kwalletmanager5",
    "org.kde.kwalletmanager",
    "kwalletmanager5",
    "Enpass",
    "KeeWeb",
    "QtPass",
    "pwsafe",
];

/// Pre-history profiles omit this field and default to enabled with DEFAULT_CLIPBOARD_HISTORY_KEEP
/// copies so protections still hold; unreadable, damaged, or newer-generation values fall back the
/// same way instead of rejecting the whole profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct ClipboardHistoryPreferences {
    /// Whether new copies are kept at all. Off keeps what is already kept.
    pub(super) remember: bool,
    /// How many copies are kept, newest first.
    pub(super) keep: u32,
    /// Programs the person chose never to remember, in the order they were
    /// added, beside [`BUILT_IN_NEVER_REMEMBER`].
    pub(super) never_remember: Vec<String>,
}

impl Default for ClipboardHistoryPreferences {
    fn default() -> Self {
        Self {
            remember: true,
            keep: DEFAULT_CLIPBOARD_HISTORY_KEEP,
            never_remember: Vec::new(),
        }
    }
}

impl<'de> Deserialize<'de> for ClipboardHistoryPreferences {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let stored = serde_json::Value::deserialize(deserializer)?;
        let defaults = Self::default();
        let remember = stored
            .get("remember")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(defaults.remember);
        let keep = stored
            .get("keep")
            .and_then(serde_json::Value::as_u64)
            .map_or(defaults.keep, |keep| {
                u32::try_from(keep.min(u64::from(MAX_CLIPBOARD_HISTORY_ENTRIES)))
                    .unwrap_or(MAX_CLIPBOARD_HISTORY_ENTRIES)
            });
        let mut never_remember = Vec::new();
        for identity in stored
            .get("never_remember")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
        {
            // A stored name that could not be added today is dropped rather
            // than refusing the profile; every name the person can still see
            // and remove is one the page could have added.
            if let Some(identity) = usable_identity(identity) {
                push_distinct(&mut never_remember, identity);
            }
        }
        never_remember.truncate(person_exclusion_room());
        Ok(Self {
            remember,
            keep,
            never_remember,
        })
    }
}

/// How many programs the person may add beside the built-in ones, so that the
/// two together always fit what the broker accepts.
pub(super) fn person_exclusion_room() -> usize {
    MAX_CLIPBOARD_HISTORY_EXCLUSIONS.saturating_sub(BUILT_IN_NEVER_REMEMBER.len())
}

fn usable_identity(identity: &str) -> Option<String> {
    let identity = identity.trim();
    (!identity.is_empty()
        && identity.len() <= MAX_CLIPBOARD_HISTORY_IDENTITY_LENGTH
        && !identity.chars().any(char::is_control))
    .then(|| identity.to_owned())
}

/// Adds `identity` unless a name differing only in letter case is already
/// there, which the broker would compare as the same program.
fn push_distinct(list: &mut Vec<String>, identity: String) {
    if !list.iter().any(|held| held.eq_ignore_ascii_case(&identity)) {
        list.push(identity);
    }
}

pub(super) fn clipboard_history_preferences(state: &DesktopState) -> ClipboardHistoryPreferences {
    persistent_state(state).clipboard_history.clone()
}

pub(super) fn clipboard_history_policy_for(
    preferences: &ClipboardHistoryPreferences,
) -> ClipboardHistoryPolicy {
    let mut never_remember = Vec::new();
    for identity in BUILT_IN_NEVER_REMEMBER {
        push_distinct(&mut never_remember, (*identity).to_owned());
    }
    for identity in &preferences.never_remember {
        push_distinct(&mut never_remember, identity.clone());
    }
    never_remember.truncate(MAX_CLIPBOARD_HISTORY_EXCLUSIONS);
    ClipboardHistoryPolicy {
        keep: if preferences.remember {
            preferences.keep.min(MAX_CLIPBOARD_HISTORY_ENTRIES)
        } else {
            0
        },
        never_remember,
    }
}

pub(super) fn clipboard_history_policy(state: &DesktopState) -> ClipboardHistoryPolicy {
    clipboard_history_policy_for(&clipboard_history_preferences(state))
}

/// The policy the manifest declares: what default preferences make. The
/// broker carries it out from the moment it adopts this generation.
pub(super) fn default_clipboard_history_policy() -> ClipboardHistoryPolicy {
    clipboard_history_policy_for(&ClipboardHistoryPreferences::default())
}

thread_local! {
    /// The policy this process last declared to the broker: at restore, or
    /// with a configuration since. Nothing in a fresh process that has not
    /// been restored, where the broker carries out the manifest's policy.
    static ASKED_FOR: RefCell<Option<ClipboardHistoryPolicy>> = const { RefCell::new(None) };
}

/// The policy a restore names, which the broker carries out from that restore
/// on; remembered as declared.
pub(super) fn restored_clipboard_history(state: &DesktopState) -> ClipboardHistoryPolicy {
    let policy = clipboard_history_policy(state);
    ASKED_FOR.with(|asked| *asked.borrow_mut() = Some(policy.clone()));
    policy
}

/// What was declared before an answer that may yet be refused.
pub(super) fn clipboard_history_checkpoint() -> Option<ClipboardHistoryPolicy> {
    ASKED_FOR.with(|asked| asked.borrow().clone())
}

/// Puts back what was declared before a refused answer, whose configuration
/// the broker never carried out.
pub(super) fn restore_clipboard_history_checkpoint(checkpoint: Option<ClipboardHistoryPolicy>) {
    ASKED_FOR.with(|asked| *asked.borrow_mut() = checkpoint);
}

pub(super) fn settle_clipboard_history(state: &DesktopState) -> DesktopAction {
    let policy = clipboard_history_policy(state);
    ASKED_FOR.with(|asked| {
        let mut asked = asked.borrow_mut();
        if asked.as_ref() == Some(&policy) {
            return DesktopAction::None;
        }
        let asked_for_nothing_yet = asked.is_none();
        *asked = Some(policy.clone());
        if asked_for_nothing_yet && policy == default_clipboard_history_policy() {
            // The broker already carries out the manifest's policy, which is
            // this one: asking for it again would change nothing.
            return DesktopAction::None;
        }
        DesktopAction::ConfigureClipboardHistory { policy }
    })
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ClipboardHistoryRequest {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        remember: bool,
        keep: u32,
        never_remember: Vec<String>,
    },
    ForgetAll {
        service: String,
        version: u32,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ClipboardHistoryReply {
    ClipboardHistory {
        version: u32,
        remember: bool,
        keep: u32,
        /// The most copies [`ClipboardHistoryRequest::Set`] may ask to keep.
        maximum: u32,
        never_remember: Vec<String>,
        /// The password managers never remembered whatever the person chose.
        always_excluded: Vec<String>,
        kept: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

fn clipboard_history_reply(request: u64, reply: &ClipboardHistoryReply) -> DesktopAction {
    json_service_reply(request, reply)
}

fn clipboard_history_unavailable(request: u64, reason: &str) -> DesktopAction {
    clipboard_history_reply(
        request,
        &ClipboardHistoryReply::Unavailable {
            version: CLIPBOARD_HISTORY_SERVICE_VERSION,
            reason: reason.to_owned(),
        },
    )
}

fn clipboard_history_standing(state: &DesktopState) -> ClipboardHistoryReply {
    let preferences = clipboard_history_preferences(state);
    ClipboardHistoryReply::ClipboardHistory {
        version: CLIPBOARD_HISTORY_SERVICE_VERSION,
        remember: preferences.remember,
        keep: preferences.keep,
        maximum: MAX_CLIPBOARD_HISTORY_ENTRIES,
        never_remember: preferences.never_remember,
        always_excluded: BUILT_IN_NEVER_REMEMBER
            .iter()
            .map(|identity| (*identity).to_owned())
            .collect(),
        kept: u32::try_from(state.clipboard_history.len()).unwrap_or(u32::MAX),
    }
}

/// Only authenticated Settings launches are routed here; choices take effect immediately because
/// the broker is asked for the new policy in the same reply.
pub(super) fn handle_clipboard_history_service_request(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<ClipboardHistoryRequest>(body) else {
        return clipboard_history_unavailable(
            request,
            "Settings sent a request this desktop does not understand. Close and reopen \
             Settings, then try again.",
        );
    };
    let (service, version) = match &call {
        ClipboardHistoryRequest::Query { service, version }
        | ClipboardHistoryRequest::Set {
            service, version, ..
        }
        | ClipboardHistoryRequest::ForgetAll { service, version } => (service.as_str(), *version),
    };
    if descriptor
        || service != CLIPBOARD_HISTORY_SERVICE
        || version != CLIPBOARD_HISTORY_SERVICE_VERSION
    {
        return clipboard_history_unavailable(
            request,
            "Settings and this desktop do not agree about the clipboard history. Close and \
             reopen Settings, then try again.",
        );
    }
    let forget = match call {
        ClipboardHistoryRequest::Query { .. } => DesktopAction::None,
        ClipboardHistoryRequest::ForgetAll { .. } => DesktopAction::ForgetClipboardHistory {
            forget: ClipboardHistoryForget::All,
        },
        ClipboardHistoryRequest::Set {
            remember,
            keep,
            never_remember,
            ..
        } => {
            let mut chosen = Vec::new();
            for identity in &never_remember {
                let Some(identity) = usable_identity(identity) else {
                    return clipboard_history_unavailable(
                        request,
                        "A program name in the list is empty, too long or holds characters \
                         that cannot be part of a name. Correct it, then try again.",
                    );
                };
                push_distinct(&mut chosen, identity);
            }
            if chosen.len() > person_exclusion_room() {
                return clipboard_history_unavailable(
                    request,
                    &format!(
                        "At most {} programs can be listed. Remove some, then try again.",
                        person_exclusion_room()
                    ),
                );
            }
            let preferences = ClipboardHistoryPreferences {
                remember,
                keep: keep.min(MAX_CLIPBOARD_HISTORY_ENTRIES),
                never_remember: chosen,
            };
            if validate_clipboard_history_policy(&clipboard_history_policy_for(&preferences))
                .is_err()
            {
                return clipboard_history_unavailable(
                    request,
                    "This desktop cannot keep the clipboard history that way. Check the \
                     programs listed, then try again.",
                );
            }
            update_persistent_state(state, |persistent| {
                persistent.clipboard_history = preferences;
            });
            DesktopAction::None
        }
    };
    desktop_actions([
        forget,
        settle_clipboard_history(state),
        clipboard_history_reply(request, &clipboard_history_standing(state)),
    ])
}

/// Adds one program to the person's never-remember list, from the Clipboard
/// heading's Shift+Delete. A program already excluded, built in or chosen,
/// changes nothing; a full list keeps what it holds.
pub(super) fn never_remember_program(state: &mut DesktopState, identity: &str) {
    let Some(identity) = usable_identity(identity) else {
        return;
    };
    if BUILT_IN_NEVER_REMEMBER
        .iter()
        .any(|held| held.eq_ignore_ascii_case(&identity))
    {
        return;
    }
    update_persistent_state(state, |persistent| {
        let list = &mut persistent.clipboard_history.never_remember;
        if list.len() < person_exclusion_room() {
            push_distinct(list, identity);
        }
    });
}

pub(super) fn report_clipboard_history_failure(
    state: &mut DesktopState,
    reason: ClipboardHistoryFailureKind,
) {
    let body = match reason {
        ClipboardHistoryFailureKind::SaveFailed => {
            "A copy could not be saved to the clipboard history. It is still on the clipboard."
        }
        ClipboardHistoryFailureKind::RestoreFailed => {
            "That copy could not be read back from the clipboard history, so the clipboard was \
             left as it was."
        }
        ClipboardHistoryFailureKind::ForgetFailed => {
            "A copy could not be removed from the clipboard history. Try forgetting it again."
        }
    };
    report_direct_notice(
        state,
        ui_static("Clipboard history").to_owned(),
        ui_static(body).to_owned(),
        None,
    );
}

#[derive(Clone, Default)]
pub(super) struct ClipboardMenuRows {
    pub(super) entries: Vec<ClipboardHistoryEntry>,
    pub(super) rows: Rc<Vec<MenuItem>>,
    /// Whether new copies are being kept, for what an empty heading says.
    pub(super) remember: bool,
    /// The day the rows' times were written against, so a copy made
    /// yesterday stops reading as today's once the clock passes midnight.
    pub(super) day: Option<(i32, u8, u8)>,
}

thread_local! {
    /// The Clipboard heading's rows, rebuilt only when the history or the
    /// person's choice changes. Held apart from the program rows so that a
    /// copy arriving never rebuilds a few hundred program rows.
    pub(super) static CLIPBOARD_MENU_ROWS: RefCell<ClipboardMenuRows> =
        RefCell::new(ClipboardMenuRows {
            remember: true,
            ..ClipboardMenuRows::default()
        });
    /// Kept copies this generation asked the broker to forget, until the
    /// history it reports leaves them out. A row the person forgot going
    /// away is the person's own change; it moves the list at once.
    static FORGOTTEN: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Called at the start of every request before menu layout: if history changes while the Clipboard
/// heading is open (other than from the user's Delete), rows veil and ignore presses for the
/// catalog settling interval so clicks cannot hit a shifted row.
pub(super) fn sync_clipboard_menu_rows(state: &DesktopState) {
    let remember = clipboard_history_preferences(state).remember;
    let day = generation_state(state)
        .clock
        .map(|now| (now.year, now.month, now.day));
    let changed = CLIPBOARD_MENU_ROWS.with(|held| {
        let held = held.borrow();
        held.entries != state.clipboard_history || held.remember != remember || held.day != day
    });
    if !changed {
        return;
    }
    let forgotten = FORGOTTEN.with(|forgotten| {
        let mut forgotten = forgotten.borrow_mut();
        forgotten.retain(|entry| {
            state
                .clipboard_history
                .iter()
                .any(|held| held.entry == *entry)
        });
        forgotten.clone()
    });
    let rows = Rc::new(
        state
            .clipboard_history
            .iter()
            .filter(|entry| !forgotten.contains(&entry.entry))
            .map(|entry| clipboard_menu_row(state, entry))
            .collect::<Vec<_>>(),
    );
    let previous = CLIPBOARD_MENU_ROWS.with(|held| {
        std::mem::replace(
            &mut *held.borrow_mut(),
            ClipboardMenuRows {
                entries: state.clipboard_history.clone(),
                rows: Rc::clone(&rows),
                remember,
                day,
            },
        )
    });
    // Rows whose identity and words are the same stand where they stood: a
    // copy being written to disk, or one the person forgot going away,
    // changes nothing they did not do themselves.
    let shown = |entries: &[ClipboardHistoryEntry]| {
        entries
            .iter()
            .filter(|entry| !forgotten.contains(&entry.entry))
            .map(|entry| (entry.entry, entry.copied_at, entry.preview.clone()))
            .collect::<Vec<_>>()
    };
    if shown(&previous.entries) != shown(&state.clipboard_history)
        && menu_session().filter == MenuFilter::Clipboard
    {
        hold_menu_list_still();
    }
}

/// Records user-requested deletion of `entry` so its disappearance immediately removes the row
/// before the broker replies and does not trigger the background-change settle hold.
pub(super) fn note_clipboard_entry_forgotten(entry: u64) {
    FORGOTTEN.with(|forgotten| {
        let mut forgotten = forgotten.borrow_mut();
        if !forgotten.contains(&entry) {
            forgotten.push(entry);
        }
    });
    CLIPBOARD_MENU_ROWS.with(|held| {
        let mut held = held.borrow_mut();
        let rows = held
            .rows
            .iter()
            .filter(|row| row.action != MenuAction::RestoreClipboard(entry))
            .cloned()
            .collect::<Vec<_>>();
        held.rows = Rc::new(rows);
    });
}

pub(super) fn clipboard_menu_rows() -> Rc<Vec<MenuItem>> {
    CLIPBOARD_MENU_ROWS.with(|held| Rc::clone(&held.borrow().rows))
}

pub(super) fn clipboard_history_remembering() -> bool {
    CLIPBOARD_MENU_ROWS.with(|held| held.borrow().remember)
}

pub(super) fn clipboard_entry(entry: u64) -> Option<ClipboardHistoryEntry> {
    CLIPBOARD_MENU_ROWS.with(|held| {
        held.borrow()
            .entries
            .iter()
            .find(|held| held.entry == entry)
            .cloned()
    })
}

pub(super) fn flattened_clipboard_preview(preview: &str) -> String {
    preview.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clipboard_file_names(preview: &str) -> Vec<String> {
    preview
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let path = line.strip_prefix("file://").unwrap_or(line);
            let last = path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(path);
            percent_decoded(last)
        })
        .collect()
}

fn percent_decoded(text: &str) -> String {
    fn hex(digit: u8) -> Option<u8> {
        char::from(digit)
            .to_digit(16)
            .and_then(|value| u8::try_from(value).ok())
    }
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

pub(super) fn clipboard_row_name(entry: &ClipboardHistoryEntry) -> String {
    match entry.kind {
        ClipboardHistoryKind::Text => {
            let line = flattened_clipboard_preview(&entry.preview);
            if line.is_empty() {
                ui_static("Empty text").to_owned()
            } else {
                line
            }
        }
        ClipboardHistoryKind::Picture => match entry.size {
            Some((width, height)) => format!("{} · {width} × {height}", ui_static("Picture")),
            None => ui_static("Picture").to_owned(),
        },
        ClipboardHistoryKind::Files => {
            let names = clipboard_file_names(&entry.preview);
            match names.as_slice() {
                [] => ui_static("Files").to_owned(),
                [one] => one.clone(),
                [first, rest @ ..] => format!(
                    "{first} {} {} {}",
                    ui_static("and"),
                    rest.len(),
                    if rest.len() == 1 {
                        ui_static("more file")
                    } else {
                        ui_static("more files")
                    }
                ),
            }
        }
    }
}

/// Uses the window's declared client_app_id (installed-app identity) or falls back to its launched
/// registry entry; the broker's generic launcher entry names no program and is never offered for
/// Shift+Delete exclusion.
pub(super) fn clipboard_entry_identity(entry: &ClipboardHistoryEntry) -> Option<&str> {
    entry
        .source
        .client_app_id
        .as_deref()
        .filter(|identity| !identity.trim().is_empty())
        .or_else(|| {
            entry
                .source
                .application_id
                .as_deref()
                .filter(|identity| *identity != DESKTOP_ENTRY_APPLICATION_ID)
        })
}

fn clipboard_entry_program(entry: &ClipboardHistoryEntry) -> (String, WindowMark) {
    let declared = [
        entry.source.client_app_id.as_deref(),
        entry
            .source
            .application_id
            .as_deref()
            .filter(|identity| *identity != DESKTOP_ENTRY_APPLICATION_ID),
    ];
    for identity in declared.into_iter().flatten() {
        if let Some(application) = own_application(identity) {
            return (
                ui_static(application.label).to_owned(),
                WindowMark::Art(application.mark),
            );
        }
        if let Some(program) = declared_program(identity) {
            return (program.label.to_string(), program.mark.clone());
        }
    }
    if entry.source.application_id.is_none() && entry.source.client_app_id.is_none() {
        return (
            ui_static("SeedDesk").to_owned(),
            WindowMark::Art(WindowIcon::Plain),
        );
    }
    (
        ui_static("A program").to_owned(),
        WindowMark::Art(WindowIcon::Plain),
    )
}

/// When a kept copy was made, as the bar's clock would say it: the time alone
/// for a copy made today, and the date before it otherwise.
fn clipboard_entry_time(state: &DesktopState, entry: &ClipboardHistoryEntry) -> Option<String> {
    let seconds = libc::time_t::try_from(entry.copied_at).ok()?;
    let tm = seeddesk_core::clock::local_time(seconds)?;
    let copied = WallClockTime {
        year: tm.tm_year + 1900,
        month: u8::try_from(tm.tm_mon + 1).ok()?,
        day: u8::try_from(tm.tm_mday).ok()?,
        hour: u8::try_from(tm.tm_hour).ok()?,
        minute: u8::try_from(tm.tm_min).ok()?,
        second: u8::try_from(tm.tm_sec.min(60)).ok()?,
    };
    let time = short_clock_label(copied);
    let today = generation_state(state).clock.is_some_and(|now| {
        (now.year, now.month, now.day) == (copied.year, copied.month, copied.day)
    });
    Some(if today {
        time
    } else {
        format!("{} {time}", short_date_label(copied))
    })
}

fn clipboard_menu_row(state: &DesktopState, entry: &ClipboardHistoryEntry) -> MenuItem {
    let name = clipboard_row_name(entry);
    let (program, mark) = clipboard_entry_program(entry);
    let copied = clipboard_entry_time(state, entry)
        .map_or_else(|| program.clone(), |time| format!("{program}, {time}"));
    let keys = match clipboard_entry_identity(entry) {
        Some(_) => format!(
            "{} {program}.",
            ui_static(
                "Enter puts it back on the clipboard. Delete forgets it. Shift+Delete also stops \
                 remembering copies from"
            )
        ),
        None => ui_static("Enter puts it back on the clipboard. Delete forgets it.").to_owned(),
    };
    let detail = format!("{copied}. {keys}");
    MenuItem {
        key: Rc::from(name.to_lowercase().as_str()),
        search: Rc::from(
            format!("{name} {} {program}", entry.preview)
                .to_lowercase()
                .as_str(),
        ),
        name: Rc::from(name.as_str()),
        detail: Rc::from(detail.as_str()),
        mark,
        filter: MenuFilter::Clipboard,
        repository: None,
        action: MenuAction::RestoreClipboard(entry.entry),
        keys: None,
    }
}

pub(super) fn clipboard_menu_empty_text(query: &str) -> &'static str {
    if !query.trim().is_empty() {
        ui_static("No kept copy answers that")
    } else if clipboard_history_remembering() {
        ui_static("Nothing is kept yet. Copies appear here as you make them.")
    } else {
        ui_static("Clipboard history is off. Turn it on in Settings, Clipboard.")
    }
}

/// Delete edits the search field while text remains after the caret and only forgets the focused
/// row when the caret is at the end (or field is empty); Shift+Delete never edits the field and
/// always acts on the row.
pub(super) fn clipboard_menu_delete(
    state: &mut DesktopState,
    shift: bool,
) -> Option<DesktopAction> {
    let session = menu_session();
    if session.filter != MenuFilter::Clipboard {
        return None;
    }
    if !shift && session.editor.caret() < session.editor.text().len() {
        return None;
    }
    let (_, output) = open_menu_output(state)?;
    if menu_catalog_settle_wait().is_some() {
        return Some(DesktopAction::None);
    }
    let (_, items) = menu_list();
    let layout = menu_layout_of(output, &items, &session)?;
    let MenuAction::RestoreClipboard(entry) = items.get(layout.selected_item()?)?.action else {
        return Some(DesktopAction::None);
    };
    let held = clipboard_entry(entry);
    note_clipboard_entry_forgotten(entry);
    if shift {
        if let Some(identity) = held.as_ref().and_then(clipboard_entry_identity) {
            never_remember_program(state, identity);
        }
    }
    Some(desktop_actions([
        DesktopAction::ForgetClipboardHistory {
            forget: ClipboardHistoryForget::Entries {
                entries: vec![entry],
            },
        },
        settle_clipboard_history(state),
    ]))
}
