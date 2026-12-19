//! Only the desktop can launch or change startup policy. The app requests it.
use crate::service_locale::{deferred, DeferredText};
use serde::{Deserialize, Serialize};
use std::{
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

fn msg(key: &'static str) -> DeferredText {
    deferred(key, &[])
}

/// How long one operation, or one admitted save's result, is waited for.
pub(super) const FOLLOW_LIMIT: Duration = Duration::from_secs(20);
/// How often the desktop is asked again about work it has not finished.
pub(super) const FOLLOW_INTERVAL: Duration = Duration::from_millis(500);
const MAX_REPLY_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub mode: String,
    pub status: String,
    pub detail: String,
    pub eligible: bool,
    pub command: String,
    pub path: String,
    pub incarnation: Option<String>,
    /// Marked a desktop tool: it lists windows, draws panels and copies the
    /// screen without asking. Only the desktop says so.
    #[serde(default)]
    pub desktop_tool: bool,
    /// Supplied only by the authenticated generation; never inferred by Settings.
    #[serde(default)]
    pub managed_principal: Option<seeddesk_app_services::background_portal::RegisteredPrincipalId>,
}
#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
pub struct View {
    pub rows: Vec<Row>,
    pub page: usize,
    pub pages: usize,
    pub busy: bool,
    pub notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanRef {
    pub scope: String,
    pub serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanKind {
    Reports,
    Catalog,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanState {
    Pending,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanCompletion {
    pub reference: ScanRef,
    pub kind: ScanKind,
    pub page: usize,
    pub state: ScanState,
    #[serde(deserialize_with = "Option::deserialize")]
    pub view: Option<View>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryRef {
    pub id: String,
    pub incarnation: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRef {
    pub session: String,
    pub request: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetState {
    Pending,
    Succeeded,
    Failed,
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetCompletion {
    pub reference: SetRef,
    pub entry: EntryRef,
    pub mode: String,
    pub page: usize,
    pub state: SetState,
    #[serde(deserialize_with = "Option::deserialize")]
    pub view: Option<View>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
}

#[derive(Debug)]
pub enum Answer {
    View(View),
    Scan(ScanCompletion),
    Set(SetCompletion),
}

#[derive(Clone, Debug, Serialize)]
pub struct Request {
    service: &'static str,
    version: u32,
    pub operation: String,
    pub page: usize,
    pub id: String,
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scan: Option<ScanRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<EntryRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    set: Option<SetRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_tool: Option<bool>,
}
impl Request {
    pub fn new(operation: &str, page: usize, id: &str, mode: Option<&str>) -> Self {
        Self {
            service: "autostart",
            version: 2,
            operation: operation.into(),
            page,
            id: id.into(),
            mode: mode.map(str::to_owned),
            scan: None,
            entry: None,
            set: None,
            desktop_tool: None,
        }
    }
    fn follow(reference: ScanRef) -> Self {
        Self {
            scan: Some(reference),
            ..Self::new("scan-result", 0, "", None)
        }
    }
    /// Start only the exact entry observed when the person first asked to
    /// confirm. An ID alone cannot name a replacement catalogue entry.
    pub fn start(page: usize, entry: &EntryRef) -> Result<Self, DeferredText> {
        if !valid_entry(entry) {
            return Err(msg("Rescan before starting this startup entry."));
        }
        Ok(Self {
            version: 3,
            entry: Some(entry.clone()),
            ..Self::new("start", page, &entry.id, None)
        })
    }
    #[cfg(test)]
    pub fn set(page: usize, row: &Row, mode: &str) -> Result<Self, DeferredText> {
        let entry = EntryRef {
            id: row.id.clone(),
            incarnation: row
                .incarnation
                .clone()
                .ok_or_else(|| msg("Rescan before changing this startup entry."))?,
        };
        Self::set_entry(page, &entry, mode)
    }
    pub fn desktop_tool(
        page: usize,
        entry: &EntryRef,
        desktop_tool: bool,
    ) -> Result<Self, DeferredText> {
        if !valid_entry(entry) {
            return Err(msg("Rescan before changing this startup entry."));
        }
        Ok(Self {
            version: 3,
            entry: Some(entry.clone()),
            desktop_tool: Some(desktop_tool),
            ..Self::new("tools", page, &entry.id, None)
        })
    }
    pub fn set_entry(page: usize, entry: &EntryRef, mode: &str) -> Result<Self, DeferredText> {
        if !valid_entry(entry) || !matches!(mode, "once" | "separate" | "disabled") {
            return Err(msg(
                "This startup entry or choice is not confirmed. Rescan before changing it.",
            ));
        }
        Ok(Self {
            version: 3,
            entry: Some(entry.clone()),
            ..Self::new("set", page, &entry.id, Some(mode))
        })
    }
    fn follow_set(reference: SetRef) -> Self {
        Self {
            version: 3,
            set: Some(reference),
            ..Self::new("set-result", 0, "", None)
        }
    }
}

pub fn start(request: Request) -> Receiver<Result<Answer, DeferredText>> {
    let (send, receive) = mpsc::sync_channel(1);
    let failed = send.clone();
    if std::thread::Builder::new()
        .name("settings-startup".into())
        .spawn(move || {
            let _ = send.send(call(&request));
            crate::wake::ring();
        })
        .is_err()
    {
        let _ = failed.send(Err(msg(
            "Could not contact the desktop. Close and reopen the app.",
        )));
    }
    receive
}

/// Runs one finite desktop exchange on a dedicated thread and wakes the window on completion.
/// If the worker cannot start or exits without answering, the closed channel signals a failure to
/// the window.
pub fn off_thread<R: Send + 'static>(job: impl FnOnce() -> R + Send + 'static) -> Receiver<R> {
    let (send, receive) = mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("settings-startup".into())
        .spawn(move || {
            let _ = send.send(job());
            crate::wake::ring();
        })
        .is_err()
    {
        crate::wake::ring();
    }
    receive
}

/// Ask the desktop to save one startup choice, and return its receipt as soon
/// as the desktop has accepted it. How the save ends is read separately with
/// [`read_set`], so a slow save holds up nothing but its own entry.
pub fn admit_set(request: &Request) -> Result<SetCompletion, DeferredText> {
    admit_set_using(request, relay, Instant::now)
}

/// Ask once how one admitted save stands. `None` means the exchange was
/// interrupted: the save is neither sent again nor given up, and is asked
/// about again later, until `deadline`.
pub fn read_set(
    request: &Request,
    reference: &SetRef,
    deadline: Instant,
) -> Result<Option<SetCompletion>, DeferredText> {
    read_set_using(request, reference, deadline, relay, Instant::now)
}

pub fn call(request: &Request) -> Result<Answer, DeferredText> {
    overview_using(request, relay, Instant::now, follow_pause)
}

fn follow_pause(interval: Duration) {
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt the desktop answers a follow-up only when asked and says
    // nothing in between
    let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(interval));
}

/// Transport replies are bounded batches. Assemble them before the window
/// accepts an answer, so navigation and preference changes always see one list.
fn overview_using(
    request: &Request,
    mut relay: impl FnMut(&[u8], Instant) -> Result<Vec<u8>, DeferredText>,
    mut now: impl FnMut() -> Instant,
    pause: impl FnMut(Duration),
) -> Result<Answer, DeferredText> {
    let deadline = now() + FOLLOW_LIMIT;
    let answer = follow_using(request, |body, _| relay(body, deadline), &mut now, pause)?;
    complete_overview(
        answer,
        &mut |body| relay(body, deadline),
        deadline,
        &mut now,
    )
}

fn complete_overview(
    mut answer: Answer,
    relay: &mut impl FnMut(&[u8]) -> Result<Vec<u8>, DeferredText>,
    deadline: Instant,
    now: &mut impl FnMut() -> Instant,
) -> Result<Answer, DeferredText> {
    let view = match &mut answer {
        Answer::View(view) => Some(view),
        Answer::Scan(scan) => scan.view.as_mut(),
        Answer::Set(saved) => saved.view.as_mut(),
    };
    if let Some(view) = view {
        let changed =
            || msg("The startup list changed while it was being read. Refresh to try again.");
        if view.page != 0 {
            return Err(changed());
        }
        let pages = view.pages;
        let mut ids = std::collections::BTreeSet::new();
        if view.rows.iter().any(|row| !ids.insert(row.id.clone())) {
            return Err(changed());
        }
        for page in 1..pages {
            check_time(deadline, now())?;
            // A short intermediate batch would leave an unexplained gap.
            if view.rows.len() != page * 12 {
                return Err(changed());
            }
            let body = serde_json::to_vec(&Request::new("query", page, "", None))
                .map_err(|error| DeferredText::from(error.to_string()))?;
            let Answer::View(next) = decode(&relay(&body)?)? else {
                return Err(changed());
            };
            if next.page != page
                || next.pages != pages
                || next.rows.is_empty()
                || next.rows.iter().any(|row| !ids.insert(row.id.clone()))
                || view.rows.len() + next.rows.len() > 256
            {
                return Err(changed());
            }
            view.busy |= next.busy;
            view.rows.extend(next.rows);
        }
        view.pages = 1;
    }
    check_time(deadline, now())?;
    Ok(answer)
}

fn valid_entry_request(request: &Request) -> bool {
    request.version == 3
        && request
            .entry
            .as_ref()
            .is_some_and(|entry| valid_entry(entry) && entry.id == request.id)
}

fn follow_using(
    request: &Request,
    mut relay: impl FnMut(&[u8], Instant) -> Result<Vec<u8>, DeferredText>,
    mut now: impl FnMut() -> Instant,
    mut pause: impl FnMut(Duration),
) -> Result<Answer, DeferredText> {
    let deadline = now() + FOLLOW_LIMIT;
    if request.operation == "set" {
        check_set_request(request)?;
    }
    if request.operation == "start" && (!valid_entry_request(request) || request.mode.is_some()) {
        return Err(msg("Rescan before starting this startup entry."));
    }
    let body = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    let mut answer = decode(&relay(&body, deadline)?)?;
    if request.operation == "set" {
        return follow_set_using(request, answer, deadline, &mut relay, &mut now, &mut pause);
    }
    let scanning = matches!(request.operation.as_str(), "refresh" | "rescan");
    if !scanning {
        check_time(deadline, now())?;
        return match answer {
            Answer::View(_) => Ok(answer),
            Answer::Scan(_) | Answer::Set(_) => {
                Err(msg("The desktop answered a different startup operation."))
            }
        };
    }
    let Answer::Scan(first) = &answer else {
        return Err(msg(
            "The desktop returned a cached list without accepting a startup inspection.",
        ));
    };
    if first.state != ScanState::Pending
        || first.page != request.page
        || (request.operation == "rescan" && first.kind != ScanKind::Catalog)
    {
        return Err(msg(
            "The desktop did not admit the requested startup inspection.",
        ));
    }
    let reference = first.reference.clone();
    let kind = first.kind;
    let page = first.page;
    let follow =
        serde_json::to_vec(&Request::follow(reference.clone())).map_err(|e| e.to_string())?;
    loop {
        check_time(deadline, now())?;
        let Answer::Scan(scan) = &answer else {
            return Err(msg(
                "The desktop returned a cached list instead of the owned inspection.",
            ));
        };
        if scan.reference != reference || scan.kind != kind || scan.page != page {
            return Err(msg(
                "The startup inspection changed while its result was being read.",
            ));
        }
        if scan.state != ScanState::Pending {
            return Ok(answer);
        }
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            check_time(deadline, now())?;
        }
        pause(FOLLOW_INTERVAL.min(remaining));
        check_time(deadline, now())?;
        answer = decode(&relay(&follow, deadline)?)?;
    }
}

fn follow_set_using(
    request: &Request,
    answer: Answer,
    deadline: Instant,
    relay: &mut impl FnMut(&[u8], Instant) -> Result<Vec<u8>, DeferredText>,
    now: &mut impl FnMut() -> Instant,
    pause: &mut impl FnMut(Duration),
) -> Result<Answer, DeferredText> {
    let reference = admitted_set(request, answer)?.reference;
    let follow =
        serde_json::to_vec(&Request::follow_set(reference.clone())).map_err(|e| e.to_string())?;
    let mut answer = None;
    loop {
        if now() >= deadline {
            return Err(msg("The startup choice may apply, but its save was not confirmed in time. Check it before trying again."));
        }
        if let Some(answer) = answer.take() {
            let saved = followed_set(request, &reference, answer)?;
            if saved.state != SetState::Pending {
                return Ok(Answer::Set(saved));
            }
        }
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            continue;
        }
        pause(FOLLOW_INTERVAL.min(remaining));
        if now() >= deadline {
            continue;
        }
        // A replacement may interrupt a read-only socket exchange. Retain the
        // same reference and deadline; the Set admission is never submitted again.
        if let Ok(bytes) = relay(&follow, deadline) {
            answer = Some(decode(&bytes)?);
        }
    }
}

/// A save may be asked for only against an entry identity the desktop gave.
fn check_set_request(request: &Request) -> Result<(), DeferredText> {
    if !valid_entry_request(request)
        || !request
            .mode
            .as_deref()
            .is_some_and(|mode| matches!(mode, "once" | "separate" | "disabled"))
    {
        return Err(msg("Rescan before changing this startup entry."));
    }
    Ok(())
}

fn matches_set_request(saved: &SetCompletion, request: &Request) -> bool {
    Some(&saved.entry) == request.entry.as_ref()
        && Some(saved.mode.as_str()) == request.mode.as_deref()
        && saved.page == request.page
}

/// The desktop's first answer to a save: its pending receipt for exactly the
/// entry, choice and page asked for, or a refusal.
fn admitted_set(request: &Request, answer: Answer) -> Result<SetCompletion, DeferredText> {
    let Answer::Set(first) = answer else {
        return Err(msg(
            "The desktop returned a list without accepting the startup save.",
        ));
    };
    if first.state != SetState::Pending || !matches_set_request(&first, request) {
        return Err(msg(
            "The desktop did not accept the requested startup choice.",
        ));
    }
    Ok(first)
}

fn followed_set(
    request: &Request,
    reference: &SetRef,
    answer: Answer,
) -> Result<SetCompletion, DeferredText> {
    let Answer::Set(saved) = answer else {
        return Err(msg(
            "The desktop returned a list instead of the startup save result.",
        ));
    };
    if &saved.reference != reference || !matches_set_request(&saved, request) {
        return Err(msg(
            "The startup save changed while its result was being read.",
        ));
    }
    Ok(saved)
}

fn admit_set_using(
    request: &Request,
    relay: impl FnOnce(&[u8], Instant) -> Result<Vec<u8>, DeferredText>,
    now: impl FnOnce() -> Instant,
) -> Result<SetCompletion, DeferredText> {
    check_set_request(request)?;
    let deadline = now() + FOLLOW_LIMIT;
    let body = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    admitted_set(request, decode(&relay(&body, deadline)?)?)
}

fn read_set_using(
    request: &Request,
    reference: &SetRef,
    deadline: Instant,
    mut relay: impl FnMut(&[u8], Instant) -> Result<Vec<u8>, DeferredText>,
    mut now: impl FnMut() -> Instant,
) -> Result<Option<SetCompletion>, DeferredText> {
    check_set_request(request)?;
    let follow =
        serde_json::to_vec(&Request::follow_set(reference.clone())).map_err(|e| e.to_string())?;
    let Ok(bytes) = relay(&follow, deadline) else {
        return Ok(None);
    };
    let saved = followed_set(request, reference, decode(&bytes)?)?;
    if saved.state == SetState::Pending {
        return Ok(Some(saved));
    }
    match complete_overview(
        Answer::Set(saved),
        &mut |body| relay(body, deadline),
        deadline,
        &mut now,
    )? {
        Answer::Set(saved) => Ok(Some(saved)),
        Answer::View(_) | Answer::Scan(_) => unreachable!("an overview keeps its answer's kind"),
    }
}

fn valid_identity(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && value.bytes().any(|b| b != b'0')
}

fn valid_entry(entry: &EntryRef) -> bool {
    !entry.id.is_empty()
        && entry.id.len() <= 255
        && !entry.id.chars().any(char::is_control)
        && valid_identity(&entry.incarnation)
}

fn valid_completion_payload(page: usize, error: &Option<String>, view: &Option<View>) -> bool {
    page < 256
        && error
            .as_ref()
            .is_none_or(|error| error.chars().count() <= 512)
        && view
            .as_ref()
            .is_none_or(|view| valid_view(view) && view.page == page)
}

fn valid_set(saved: &SetCompletion) -> bool {
    let state = match saved.state {
        SetState::Pending => saved.view.is_none() && saved.error.is_none(),
        SetState::Succeeded => saved.view.is_some() && saved.error.is_none(),
        SetState::Failed | SetState::Unconfirmed => {
            saved.error.as_ref().is_some_and(|error| !error.is_empty())
        }
    };
    state
        && valid_entry(&saved.entry)
        && valid_identity(&saved.reference.session)
        && valid_identity(&saved.reference.request)
        && matches!(saved.mode.as_str(), "once" | "separate" | "disabled")
        && valid_completion_payload(saved.page, &saved.error, &saved.view)
}

fn check_time(deadline: Instant, now: Instant) -> Result<(), DeferredText> {
    if now >= deadline {
        Err(msg("Startup inspection was not confirmed in time. It may still be running; refresh later to ask again."))
    } else {
        Ok(())
    }
}

#[cfg(not(test))]
fn relay(body: &[u8], deadline: Instant) -> Result<Vec<u8>, DeferredText> {
    seeddesk_app_services::desktop_service::call_for_answer_until(body, deadline)
        .map_err(|error| DeferredText::from(error.to_string()))
}
#[cfg(test)]
fn relay(_: &[u8], _: Instant) -> Result<Vec<u8>, DeferredText> {
    Err("No fixture desktop connected.".into())
}

fn valid_view(view: &View) -> bool {
    view.page < 256
        && (1..=22).contains(&view.pages)
        && view.rows.len() <= 12
        && view
            .notice
            .as_ref()
            .is_none_or(|notice| notice.len() <= 8192)
        && view.rows.iter().all(|row| {
            !row.id.is_empty()
                && row.id.len() <= 255
                && row.name.chars().count() <= 120
                && matches!(row.mode.as_str(), "once" | "separate" | "disabled")
                && row.status.len() <= 4096
                && row.detail.len() <= 4096
                && row.command.chars().count() <= 512
                && row.path.chars().count() <= 512
                && row.incarnation.as_deref().is_none_or(valid_identity)
        })
}

fn valid_scan(scan: &ScanCompletion) -> bool {
    let state = match scan.state {
        ScanState::Pending => scan.view.is_none() && scan.error.is_none(),
        ScanState::Succeeded => scan.view.is_some() && scan.error.is_none(),
        ScanState::Failed => scan.error.as_ref().is_some_and(|error| !error.is_empty()),
    };
    valid_identity(&scan.reference.scope)
        && scan.reference.serial != 0
        && state
        && valid_completion_payload(scan.page, &scan.error, &scan.view)
}

fn decode_checked<T: for<'de> Deserialize<'de>>(
    value: serde_json::Value,
    validate: impl FnOnce(&T) -> bool,
    incomplete: &'static str,
    invalid: &'static str,
) -> Result<T, DeferredText> {
    let parsed: T = serde_json::from_value(value).map_err(|_| msg(incomplete))?;
    validate(&parsed)
        .then_some(parsed)
        .ok_or_else(|| msg(invalid))
}

fn decode(answer: &[u8]) -> Result<Answer, DeferredText> {
    if answer.len() > MAX_REPLY_BYTES {
        return Err(msg("The desktop sent an oversized startup reply."));
    }
    let value: serde_json::Value = serde_json::from_slice(answer)
        .map_err(|_| msg("The desktop sent an unreadable startup reply."))?;
    if value["version"] != 2 && value["version"] != 3 {
        return Err(msg(
            "This desktop does not support this version of the Startup Applications page.",
        ));
    }
    if value["result"] == "unavailable" {
        return Err(value["reason"]
            .as_str()
            .map(DeferredText::from)
            .unwrap_or_else(|| msg("Startup controls are unavailable.")));
    }
    if value["result"] == "autostart_set" && value["version"] == 3 {
        return decode_checked(
            value["set"].clone(),
            valid_set,
            "The desktop sent an incomplete startup save result.",
            "The desktop sent an invalid startup save result.",
        )
        .map(Answer::Set);
    }
    if value["result"] == "autostart_scan" && value["version"] == 2 {
        return decode_checked(
            value["scan"].clone(),
            valid_scan,
            "The desktop sent an incomplete startup inspection.",
            "The desktop sent an invalid startup inspection.",
        )
        .map(Answer::Scan);
    }
    if value["result"] != "autostart" {
        return Err(msg("The desktop did not answer about startup entries."));
    }
    decode_checked(
        value,
        valid_view,
        "The startup list is incomplete. Refresh to try again.",
        "The startup list exceeds its supported bounds.",
    )
    .map(Answer::View)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn batch(page: usize, total: usize) -> serde_json::Value {
        serde_json::json!({"version":2, "result":"autostart", "page":page,
            "pages":total.div_ceil(12), "busy":false, "notice":null,
            "rows":(page * 12..((page + 1) * 12).min(total)).map(|i| serde_json::json!({
                "id":format!("{i}.desktop"), "name":format!("Program {i}"),
                "mode":"once", "status":"Ready", "detail":"", "eligible":true,
                "command":"", "path":"", "incarnation":"1234567890abcdef1234567890abcdef"
            })).collect::<Vec<_>>()})
    }

    #[test]
    fn every_operation_delivers_one_overview_including_entries_after_the_first_batch() {
        for operation in ["query", "refresh", "rescan", "start", "set"] {
            let request = if operation == "set" {
                set_request()
            } else if operation == "start" {
                Request::start(0, set_request().entry.as_ref().unwrap()).unwrap()
            } else {
                Request::new(operation, 0, "", None)
            };
            let clock = std::cell::Cell::new(Instant::now());
            let deadline = clock.get() + FOLLOW_LIMIT;
            let mut calls = Vec::new();
            let answer = overview_using(
                &request,
                |body, end| {
                    assert_eq!(end, deadline);
                    let call: serde_json::Value = serde_json::from_slice(body).unwrap();
                    let page = call["page"].as_u64().unwrap() as usize;
                    let op = call["operation"].as_str().unwrap();
                    let reply = match op {
                        "refresh" | "rescan" => scan_reply(7, "pending"),
                        "scan-result" => {
                            let mut reply = scan_reply(7, "succeeded");
                            reply["scan"]["view"] = batch(0, 40);
                            reply
                        }
                        "set" => set_reply("pending"),
                        "set-result" => {
                            let mut reply = set_reply("succeeded");
                            reply["set"]["view"] = batch(0, 40);
                            reply
                        }
                        _ => batch(page, 40),
                    };
                    calls.push(call);
                    Ok(serde_json::to_vec(&reply).unwrap())
                },
                || clock.get(),
                |duration| clock.set(clock.get() + duration),
            )
            .unwrap();
            let view = match answer {
                Answer::View(view) => view,
                Answer::Scan(scan) => scan.view.unwrap(),
                Answer::Set(saved) => saved.view.unwrap(),
            };
            assert_eq!(view.rows.len(), 40);
            assert_eq!(view.rows[39].id, "39.desktop");
            assert_eq!((view.page, view.pages), (0, 1));
            for (page, call) in calls[calls.len() - 3..].iter().enumerate() {
                assert_eq!(call["operation"], "query");
                assert_eq!(call["page"], page + 1);
            }
        }
    }

    #[test]
    fn manual_start_carries_the_captured_entry_and_refuses_id_only_or_malformed_requests() {
        let entry = set_request().entry.unwrap();
        let request = Request::start(7, &entry).unwrap();
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "service":"autostart", "version":3, "operation":"start", "page":7,
                "id":entry.id, "entry":entry, "mode":null
            })
        );
        let mut id_only_v3 = Request::new("start", 0, &request.id, None);
        id_only_v3.version = 3;
        let mut wrong_id = request.clone();
        wrong_id.id = "replacement.desktop".into();
        let mut with_mode = request.clone();
        with_mode.mode = Some("once".into());
        let mut invalid = request.clone();
        invalid.entry.as_mut().unwrap().incarnation.clear();
        assert!(Request::start(0, invalid.entry.as_ref().unwrap()).is_err());
        for invalid in [
            Request::new("start", 0, &request.id, None),
            id_only_v3,
            wrong_id,
            with_mode,
            invalid,
        ] {
            assert!(follow_using(
                &invalid,
                |_, _| panic!("invalid start reached transport"),
                Instant::now,
                |_| {}
            )
            .is_err());
        }
    }

    #[test]
    fn incomplete_changed_and_late_batches_never_replace_the_overview() {
        for fault in [
            "page",
            "pages",
            "duplicate",
            "empty",
            "late",
            "unavailable",
            "short",
            "oversized",
        ] {
            let clock = std::cell::Cell::new(Instant::now());
            let mut calls = 0;
            let result = overview_using(
                &Request::new("query", 0, "", None),
                |_, deadline| {
                    let mut reply = batch(calls, if fault == "oversized" { 264 } else { 25 });
                    if calls == 0 && fault == "short" {
                        reply["rows"].as_array_mut().unwrap().pop();
                    }
                    if calls > 0 {
                        match fault {
                            "page" => reply["page"] = serde_json::json!(0),
                            "pages" => reply["pages"] = serde_json::json!(4),
                            "duplicate" => reply["rows"][0]["id"] = serde_json::json!("0.desktop"),
                            "empty" => reply["rows"] = serde_json::json!([]),
                            "late" => clock.set(deadline),
                            "unavailable" => return Err("Desktop disconnected.".into()),
                            _ => {}
                        }
                    }
                    calls += 1;
                    Ok(serde_json::to_vec(&reply).unwrap())
                },
                || clock.get(),
                |_| panic!("queries do not wait"),
            );
            assert!(result.is_err(), "{fault}");
        }
    }

    #[test]
    fn wire_contract_and_failure_detail() {
        let request =
            serde_json::to_value(Request::new("set", 0, "reader.desktop", Some("separate")))
                .unwrap();
        assert_eq!(
            request,
            serde_json::json!({"service":"autostart","version":2,"operation":"set","page":0,"id":"reader.desktop","mode":"separate"})
        );
        let error = decode(br#"{"version":2,"result":"unavailable","reason":"Rescan first."}"#)
            .unwrap_err();
        assert_eq!(error, "Rescan first.");
        assert!(decode(br#"{"version":1,"result":"autostart"}"#).is_err());
    }
    fn scan_reply(serial: u64, state: &str) -> serde_json::Value {
        serde_json::json!({
            "version":2, "result":"autostart_scan", "scan": {
                "reference":{"scope":"1234567890abcdef1234567890abcdef","serial":serial},
                "kind":"catalog", "page":0, "state":state,
                "view": if state == "pending" { serde_json::Value::Null } else {
                    serde_json::json!({"rows":[],"page":0,"pages":1,"busy":false,"notice":null})
                },
                "error": if state == "failed" { serde_json::json!("Inspection failed.") } else {
                    serde_json::Value::Null
                }
            }
        })
    }

    fn cached_view(version: u32) -> serde_json::Value {
        serde_json::json!({
            "version": version, "result": "autostart", "rows": [],
            "page": 0, "pages": 1, "busy": false, "notice": null
        })
    }

    fn run_follow<F>(
        request: &Request,
        mut respond: F,
    ) -> (
        Result<Answer, crate::service_locale::DeferredText>,
        Vec<serde_json::Value>,
        Duration,
    )
    where
        F: FnMut(
            &serde_json::Value,
            Instant,
            Instant,
            usize,
            &std::cell::Cell<Instant>,
        ) -> Result<serde_json::Value, crate::service_locale::DeferredText>,
    {
        let clock = std::cell::Cell::new(Instant::now());
        let start = clock.get();
        let mut requests = Vec::new();
        let result = follow_using(
            request,
            |body, deadline| {
                let call: serde_json::Value = serde_json::from_slice(body).unwrap();
                requests.push(call.clone());
                respond(&call, start, deadline, requests.len(), &clock)
                    .map(|value| serde_json::to_vec(&value).unwrap())
            },
            || clock.get(),
            |duration| clock.set(clock.get() + duration),
        );
        (result, requests, clock.get() - start)
    }

    fn run_follow_no_wait(
        request: &Request,
        reply: serde_json::Value,
    ) -> (Result<Answer, crate::service_locale::DeferredText>, usize) {
        let mut calls = 0;
        let result = follow_using(
            request,
            |_, _| {
                calls += 1;
                Ok(serde_json::to_vec(&reply).unwrap())
            },
            Instant::now,
            |_| panic!("invalid or cached admission cannot be followed"),
        );
        (result, calls)
    }

    #[test]
    fn one_admission_is_followed_by_only_reads_of_its_exact_reference() {
        let (answer, requests, elapsed) = run_follow(
            &Request::new("refresh", 0, "", None),
            |_, start, deadline, count, _| {
                assert_eq!(deadline, start + FOLLOW_LIMIT);
                Ok(scan_reply(
                    7,
                    if count < 3 { "pending" } else { "succeeded" },
                ))
            },
        );
        let Answer::Scan(scan) = answer.unwrap() else {
            panic!("the accepted scan result")
        };
        assert_eq!(scan.state, ScanState::Succeeded);
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0]["operation"], "refresh");
        for request in &requests[1..] {
            assert_eq!(request["operation"], "scan-result");
            assert_eq!(
                request["scan"],
                scan_reply(7, "pending")["scan"]["reference"]
            );
        }
        assert_eq!(elapsed, FOLLOW_INTERVAL * 2);
    }

    #[test]
    fn cached_lists_and_changed_scan_owners_never_complete_refresh() {
        let cached = cached_view(2);
        let mut replacements = vec![cached.clone(), scan_reply(8, "succeeded")];
        for (field, value) in [
            ("kind", serde_json::json!("reports")),
            ("page", serde_json::json!(1)),
        ] {
            let mut reply = scan_reply(7, "succeeded");
            reply["scan"][field] = value.clone();
            if field == "page" {
                reply["scan"]["view"]["page"] = value;
            }
            replacements.push(reply);
        }
        let mut foreign = scan_reply(7, "succeeded");
        foreign["scan"]["reference"]["scope"] =
            serde_json::json!("abcdef1234567890abcdef1234567890");
        replacements.push(foreign);
        for replacement in replacements {
            let (result, requests, _) =
                run_follow(&Request::new("rescan", 0, "", None), |_, _, _, count, _| {
                    Ok(if count == 1 {
                        scan_reply(7, "pending")
                    } else {
                        replacement.clone()
                    })
                });
            assert!(result.is_err());
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0]["operation"], "rescan");
            assert_eq!(requests[1]["operation"], "scan-result");
        }
        let (result, calls) = run_follow_no_wait(&Request::new("refresh", 0, "", None), cached);
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn pending_and_late_completions_expire_without_resending_the_mutation() {
        for late_success in [false, true] {
            let (result, requests, elapsed) = run_follow(
                &Request::new("refresh", 0, "", None),
                |_, _, deadline, count, clock| {
                    let late = late_success && count > 1;
                    if late {
                        clock.set(deadline);
                    }
                    Ok(scan_reply(7, if late { "succeeded" } else { "pending" }))
                },
            );
            assert!(result.unwrap_err().contains("not confirmed in time"));
            assert_eq!(elapsed, FOLLOW_LIMIT);
            assert_eq!(
                requests
                    .iter()
                    .filter(|r| r["operation"] == "refresh")
                    .count(),
                1
            );
            assert!(requests[1..]
                .iter()
                .all(|r| r["operation"] == "scan-result"));
        }
    }

    #[test]
    fn explicit_scan_failure_retains_its_partial_view_without_becoming_success() {
        let (answer, requests, _) =
            run_follow(&Request::new("rescan", 0, "", None), |_, _, _, count, _| {
                Ok(scan_reply(7, if count == 1 { "pending" } else { "failed" }))
            });
        let Answer::Scan(scan) = answer.unwrap() else {
            panic!("the failed owned scan")
        };
        assert_eq!(scan.state, ScanState::Failed);
        assert!(scan.view.is_some());
        assert_eq!(scan.error.as_deref(), Some("Inspection failed."));
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn scan_fields_and_encoded_limits_are_validated_before_following() {
        let mut bad = Vec::new();
        let mut missing = scan_reply(7, "pending");
        missing["scan"].as_object_mut().unwrap().remove("view");
        bad.push(missing);
        let mut zero = scan_reply(0, "pending");
        bad.push(zero.clone());
        zero["scan"]["reference"]["serial"] = serde_json::json!(7);
        zero["scan"]["reference"]["scope"] = serde_json::json!("0".repeat(32));
        bad.push(zero);
        let mut success = scan_reply(7, "succeeded");
        success["scan"]["view"] = serde_json::Value::Null;
        bad.push(success);
        let mut oversized = scan_reply(7, "failed");
        oversized["scan"]["error"] = serde_json::json!("x".repeat(MAX_REPLY_BYTES));
        bad.push(oversized);
        for reply in bad {
            let (result, calls) = run_follow_no_wait(&Request::new("refresh", 0, "", None), reply);
            assert!(result.is_err());
            assert_eq!(calls, 1);
        }
    }

    fn set_request() -> Request {
        Request::set(
            0,
            &Row {
                id: "reader.desktop".into(),
                incarnation: Some("1234567890abcdef1234567890abcdef".into()),
                ..Row::default()
            },
            "separate",
        )
        .unwrap()
    }

    fn set_reply(state: &str) -> serde_json::Value {
        serde_json::json!({
            "version":3, "result":"autostart_set", "set": {
                "reference": {
                    "session":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "request":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                },
                "entry": {
                    "id":"reader.desktop",
                    "incarnation":"1234567890abcdef1234567890abcdef"
                },
                "mode":"separate", "page":0, "state":state,
                "view": if state == "pending" { serde_json::Value::Null } else {
                    serde_json::json!({"rows":[],"page":0,"pages":1,"busy":false,"notice":null})
                },
                "error": if matches!(state, "failed" | "unconfirmed") {
                    serde_json::json!("The startup save was not confirmed.")
                } else { serde_json::Value::Null }
            }
        })
    }

    #[test]
    fn save_admission_is_sent_once_and_interrupted_follow_reads_keep_its_deadline() {
        let (answer, requests, elapsed) =
            run_follow(&set_request(), |_, start, deadline, count, _| {
                assert_eq!(deadline, start + FOLLOW_LIMIT);
                if count == 2 {
                    return Err("generation socket replaced".into());
                }
                Ok(set_reply(if count < 4 { "pending" } else { "succeeded" }))
            });
        let Answer::Set(saved) = answer.unwrap() else {
            panic!("an actual save result")
        };
        assert_eq!(saved.state, SetState::Succeeded);
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0]["operation"], "set");
        assert_eq!(requests[0]["version"], 3);
        assert_eq!(requests[0]["entry"], set_reply("pending")["set"]["entry"]);
        for request in &requests[1..] {
            assert_eq!(request["operation"], "set-result");
            assert_eq!(request["set"], set_reply("pending")["set"]["reference"]);
            assert_eq!(request["id"], "");
            assert!(request["mode"].is_null());
            assert!(request.get("entry").is_none());
        }
        assert_eq!(elapsed, FOLLOW_INTERVAL * 3);
    }

    #[test]
    fn save_requires_observed_entry_authority_and_never_replays_a_lost_admission() {
        assert!(Request::set(0, &Row::default(), "separate").is_err());
        let mut invalid = set_request();
        invalid.entry.as_mut().unwrap().incarnation = "0".repeat(32);
        for request in [
            invalid,
            Request::new("set", 0, "reader.desktop", Some("separate")),
        ] {
            let (result, requests, _) = run_follow(&request, |_, _, _, _, _| {
                Err("must not contact the desktop".into())
            });
            assert!(result.is_err());
            assert!(requests.is_empty());
        }
        let (result, requests, _) = run_follow(&set_request(), |_, _, _, _, _| {
            Err("admission reply lost".into())
        });
        assert_eq!(result.unwrap_err(), "admission reply lost");
        assert_eq!(requests.len(), 1);
    }

    #[test]
    fn a_save_cannot_follow_cached_or_foreign_request_entry_choice_or_page_results() {
        let cached = cached_view(3);
        let mut replacements = vec![cached.clone()];
        for field in ["session", "request"] {
            let mut value = set_reply("succeeded");
            value["set"]["reference"][field] =
                serde_json::json!("cccccccccccccccccccccccccccccccc");
            replacements.push(value);
        }
        for (field, replacement) in [
            ("id", "another.desktop"),
            ("incarnation", "dddddddddddddddddddddddddddddddd"),
        ] {
            let mut value = set_reply("succeeded");
            value["set"]["entry"][field] = serde_json::json!(replacement);
            replacements.push(value);
        }
        let mut mode = set_reply("succeeded");
        mode["set"]["mode"] = serde_json::json!("disabled");
        replacements.push(mode);
        let mut page = set_reply("succeeded");
        page["set"]["page"] = serde_json::json!(1);
        page["set"]["view"]["page"] = serde_json::json!(1);
        replacements.push(page);
        for replacement in replacements {
            let (result, requests, _) = run_follow(&set_request(), |_, _, _, count, _| {
                Ok(if count == 1 {
                    set_reply("pending")
                } else {
                    replacement.clone()
                })
            });
            assert!(result.is_err());
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[1]["operation"], "set-result");
        }
        for first in [cached, set_reply("succeeded")] {
            let (result, calls) = run_follow_no_wait(&set_request(), first);
            assert!(result.is_err());
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn pending_or_late_saves_expire_without_resubmission_and_terminal_failures_are_explicit() {
        for late_success in [false, true] {
            let (result, requests, elapsed) =
                run_follow(&set_request(), |_, _, deadline, count, clock| {
                    let state = if late_success && count == 2 {
                        clock.set(deadline);
                        "succeeded"
                    } else {
                        "pending"
                    };
                    Ok(set_reply(state))
                });
            assert!(result.unwrap_err().contains("not confirmed in time"));
            assert_eq!(elapsed, FOLLOW_LIMIT);
            assert!(requests
                .iter()
                .skip(1)
                .all(|request| request["operation"] == "set-result"));
            assert!(requests.len() <= 40);
        }
        for (state, expected) in [
            ("failed", SetState::Failed),
            ("unconfirmed", SetState::Unconfirmed),
        ] {
            let (result, requests, _) = run_follow(&set_request(), |_, _, _, count, _| {
                Ok(set_reply(if count == 1 { "pending" } else { state }))
            });
            let Answer::Set(saved) = result.unwrap() else {
                panic!("the declared terminal save result")
            };
            assert_eq!(saved.state, expected);
            assert_eq!(
                saved.error.as_deref(),
                Some("The startup save was not confirmed.")
            );
            assert_eq!(requests.len(), 2);
        }
    }

    #[test]
    fn a_save_is_admitted_in_one_exchange_and_its_receipt_is_read_once_per_question() {
        let clock = Instant::now();
        let deadline = clock + FOLLOW_LIMIT;
        let mut calls = Vec::new();
        let receipt = admit_set_using(
            &set_request(),
            |body, end| {
                assert_eq!(end, deadline);
                calls.push(serde_json::from_slice::<serde_json::Value>(body).unwrap());
                Ok(serde_json::to_vec(&set_reply("pending")).unwrap())
            },
            || clock,
        )
        .unwrap();
        assert_eq!(receipt.state, SetState::Pending);
        assert_eq!(calls.len(), 1, "admission never waits for the save");
        assert_eq!(calls[0]["operation"], "set");
        for first in [cached_view(3), set_reply("succeeded")] {
            assert!(admit_set_using(
                &set_request(),
                |_, _| Ok(serde_json::to_vec(&first).unwrap()),
                || clock,
            )
            .is_err());
        }

        let mut reads = Vec::new();
        let pending = read_set_using(
            &set_request(),
            &receipt.reference,
            deadline,
            |body, end| {
                assert_eq!(end, deadline);
                reads.push(serde_json::from_slice::<serde_json::Value>(body).unwrap());
                Ok(serde_json::to_vec(&set_reply("pending")).unwrap())
            },
            || clock,
        )
        .unwrap()
        .unwrap();
        assert_eq!(pending.state, SetState::Pending);
        assert_eq!(reads.len(), 1, "one question, no waiting");
        assert_eq!(reads[0]["operation"], "set-result");
        assert_eq!(reads[0]["set"], set_reply("pending")["set"]["reference"]);
        assert!(
            read_set_using(
                &set_request(),
                &receipt.reference,
                deadline,
                |_, _| Err("generation socket replaced".into()),
                || clock,
            )
            .unwrap()
            .is_none(),
            "an interrupted question leaves the save unknown, not failed"
        );
        let done = read_set_using(
            &set_request(),
            &receipt.reference,
            deadline,
            |_, _| Ok(serde_json::to_vec(&set_reply("succeeded")).unwrap()),
            || clock,
        )
        .unwrap()
        .unwrap();
        assert_eq!(done.state, SetState::Succeeded);
        assert!(done.view.is_some());
        let mut foreign = set_reply("succeeded");
        foreign["set"]["reference"]["request"] =
            serde_json::json!("cccccccccccccccccccccccccccccccc");
        assert!(read_set_using(
            &set_request(),
            &receipt.reference,
            deadline,
            |_, _| Ok(serde_json::to_vec(&foreign).unwrap()),
            || clock,
        )
        .is_err());
    }

    #[test]
    fn save_decoder_requires_complete_bounded_and_owned_terminal_records() {
        for field in ["view", "error"] {
            let mut value = set_reply("pending");
            value["set"].as_object_mut().unwrap().remove(field);
            assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        }
        let mut values = Vec::new();
        let mut wrong = set_reply("succeeded");
        wrong["set"]["reference"]["request"] = serde_json::json!("0".repeat(32));
        values.push(wrong);
        let mut unknown = set_reply("succeeded");
        unknown["set"]["extra"] = serde_json::json!(true);
        values.push(unknown);
        let mut incomplete = set_reply("succeeded");
        incomplete["set"]["view"] = serde_json::Value::Null;
        values.push(incomplete);
        let mut oversized = set_reply("failed");
        oversized["set"]["error"] = serde_json::json!("x".repeat(513));
        values.push(oversized);
        for value in values {
            assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        }
        let unavailable =
            br#"{"version":3,"result":"unavailable","reason":"That save is no longer retained."}"#;
        assert_eq!(
            decode(unavailable).unwrap_err(),
            "That save is no longer retained."
        );
    }
}
