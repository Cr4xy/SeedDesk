//! Descriptive rows and exact deliberate actions. A row never grants native custody.
use seeddesk_app_services::obex_protocol::{self as p, recovered as r};

use super::locale::{format as fmt, text as tr};
use crate::obex::{ServiceBinding, View};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::pages::bluetooth) enum Key {
    Toolbar,
    Notice,
    Receive(p::RequestId),
    Transfer(p::RequestId),
    Pending(p::RequestId),
    Scan(p::RequestId),
    Recovered(r::Id),
    Recovery(p::RequestId),
    ReceiveCleanup(p::RequestId),
    Provider(p::RequestId),
}

/// Permission to ask the retained Controller, never evidence of native readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::pages::bluetooth) struct Availability(bool);
impl Availability {
    pub const fn disabled() -> Self {
        Self(false)
    }
    pub const fn for_controller(accepting_requests: bool) -> Self {
        Self(accepting_requests)
    }
    pub const fn permits_new(self) -> bool {
        self.0
    }
    #[cfg(test)]
    pub const fn synthetic() -> Self {
        Self::for_controller(true)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::pages::bluetooth) enum Action {
    Back,
    CheckFileAccess,
    Send {
        device: p::DeviceId,
        binding: ServiceBinding,
    },
    Receive {
        bluez: p::ProviderId,
        binding: ServiceBinding,
    },
    Scan,
    Approve {
        offer: p::IncomingOffer,
        directory: p::DirectoryId,
    },
    Save {
        transfer: p::TransferId,
        stage: p::StageId,
        directory: p::DirectoryId,
    },
    SaveRecovered(r::Id),
    DiscardRecovered(r::Id),
    Request(p::Request),
    CancelChooser,
}
impl Action {
    pub fn new_admission(&self) -> bool {
        matches!(
            self,
            Self::Send { .. }
                | Self::Receive { .. }
                | Self::Scan
                | Self::Approve { .. }
                | Self::SaveRecovered(_)
                | Self::DiscardRecovered(_)
                | Self::Request(
                    p::Request::Send { .. }
                        | p::Request::EnableReceive(_)
                        | p::Request::Approve { .. }
                        | p::Request::Recovery(
                            r::Request::Scan { .. }
                                | r::Request::Save { .. }
                                | r::Request::Discard { .. }
                        )
                )
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::pages::bluetooth) struct Button {
    pub label: &'static str,
    pub action: Action,
    pub enabled: bool,
}
impl Button {
    pub(super) fn new(label: &'static str, action: Action, availability: Availability) -> Self {
        let enabled = !action.new_admission() || availability.permits_new();
        Self {
            label,
            action,
            enabled,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::pages::bluetooth) struct Row {
    pub key: Key,
    pub title: String,
    pub detail: Vec<String>,
    /// A suggestion only. The person's edit is retained separately, by exact row key.
    pub name: Option<String>,
    pub buttons: Vec<Button>,
}
impl Row {
    pub(super) fn new(key: Key, title: impl Into<String>) -> Self {
        Self {
            key,
            title: title.into(),
            detail: Vec::new(),
            name: None,
            buttons: Vec::new(),
        }
    }
    pub(super) fn button(
        &mut self,
        label: &'static str,
        action: Action,
        availability: Availability,
    ) {
        self.buttons.push(Button::new(label, action, availability));
    }
    fn request(&mut self, label: &'static str, request: p::Request) {
        self.button(label, Action::Request(request), Availability::disabled());
    }
    fn note(&mut self, key: &'static str) {
        self.detail.push(tr(key).into());
    }
    fn line(&mut self, text: impl Into<String>) {
        self.detail.push(text.into());
    }
    fn retry_cleanup(&mut self, error: Option<&String>, request: p::Request) {
        if let Some(error) = error {
            self.line(error);
            self.request("Retry cleanup", request);
        }
    }
}

fn pending_row(
    request: p::RequestId,
    title: impl Into<String>,
    note: Option<&'static str>,
    problem: Option<&String>,
    retry: bool,
) -> Row {
    let mut row = Row::new(Key::Pending(request), title);
    if let Some(note) = note {
        row.note(note);
    }
    if retry {
        row.retry_cleanup(problem, p::Request::RetryCleanup { request });
    } else if let Some(problem) = problem {
        row.line(problem);
    }
    row.request("Stop", p::Request::StopStarting { request });
    row
}

pub(super) fn rows(view: &View, availability: Availability) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut notice = Row::new(Key::Notice, tr("Transfer information"));
    if !availability.permits_new() {
        notice.note("New file operations are unavailable in this window.");
    }
    for message in [
        &view.send_unavailable,
        &view.receive_unavailable,
        &view.recovery_unavailable,
        &view.actor_cleanup,
        &view.snapshot.agent_error,
    ]
    .into_iter()
    .flatten()
    {
        if !notice.detail.contains(message) {
            notice.line(message);
        }
    }
    if let Some(message) = &view.notice {
        let text = crate::service_locale::DeferredText::from(message.clone()).to_string();
        if !notice.detail.contains(&text) {
            notice.line(text);
        }
    }
    if let Some(request) = view.actor_cleanup_request {
        notice.request("Retry cleanup", p::Request::RetryCleanup { request });
    }
    if !notice.detail.is_empty() {
        rows.push(notice);
    }
    rows.extend(view.pending.iter().map(|pending| {
        pending_row(
            pending.request,
            &pending.display_name,
            Some("Preparing the selected file. Waiting for file access and the Bluetooth service."),
            pending.problem.as_ref(),
            true,
        )
    }));
    rows.extend(view.pending_receive.iter().map(|pending| {
        pending_row(
            pending.request,
            tr("Preparing receive folder"),
            Some("Receiving is not ready yet."),
            pending.problem.as_ref(),
            true,
        )
    }));
    rows.extend(view.pending_recovery.iter().map(|pending| {
        pending_row(
            pending.request,
            tr("Preparing a fresh save folder"),
            None,
            pending.problem.as_ref(),
            false,
        )
    }));
    if let Some(consent) = &view.snapshot.receive {
        let mut row = Row::new(Key::Receive(consent.id), tr("Incoming files"));
        row.note(if view.snapshot.receive_ready {
            "Ready to receive offers. Every file still needs your approval."
        } else {
            "Receiving is not ready yet."
        });
        row.request(
            "Stop receiving",
            p::Request::DisableReceive {
                consent: consent.id,
            },
        );
        rows.push(row);
    }
    if let Some(consent) = &view.snapshot.retiring_receive {
        let mut row = Row::new(Key::Receive(consent.id), tr("Finishing receive cleanup"));
        row.note("New offers are refused. Already admitted data is still being accounted for.");
        row.request(
            "Retry cleanup",
            p::Request::RetryReceiveCleanup {
                consent: consent.id,
            },
        );
        rows.push(row);
    }
    rows.extend(
        view.snapshot
            .transfers
            .iter()
            .map(|t| transfer_row(t, view, availability)),
    );
    for request in &view.receive_cleanup_requests {
        let action = Action::Request(p::Request::RetryCleanup { request: *request });
        if let Some(row) = rows
            .iter_mut()
            .find(|r| matches!(r.key, Key::Transfer(id) | Key::Pending(id) if id == *request))
        {
            if !row.buttons.iter().any(|b| b.action == action) {
                row.button("Retry cleanup", action, availability);
            }
        } else {
            let mut row = Row::new(Key::ReceiveCleanup(*request), tr("Received-file cleanup"));
            row.note("Received data still needs cleanup or confirmation of safe keeping.");
            row.button("Retry cleanup", action, availability);
            rows.push(row);
        }
    }
    for scan in &view.snapshot.recovered.scans {
        let mut row = Row::new(Key::Scan(scan.id), tr("Kept files"));
        row.detail.extend(scan.notices.clone());
        match &scan.phase {
            r::ScanPhase::Scanning => {
                row.note("Looking for kept files. An unfinished scan is not an empty result.");
                row.request(
                    "Finish review",
                    p::Request::Recovery(r::Request::Release { scan: scan.id }),
                );
            }
            r::ScanPhase::Ready => {
                if scan.items.is_empty() {
                    row.note("No kept files were found.");
                }
                row.request(
                    "Finish review",
                    p::Request::Recovery(r::Request::Release { scan: scan.id }),
                );
            }
            r::ScanPhase::Releasing { error, .. } => {
                row.note("Finishing the kept-file review.");
                if let Some(error) = error {
                    row.line(error);
                    row.request(
                        "Retry release",
                        p::Request::Recovery(r::Request::RetryRelease { scan: scan.id }),
                    );
                }
            }
            r::ScanPhase::Released => {
                row.note("Kept-file review finished. Files left here remain kept for later.");
                row.request(
                    "Dismiss",
                    p::Request::Recovery(r::Request::Acknowledge { scan: scan.id }),
                );
            }
        }
        rows.push(row);
        for item in &scan.items {
            let mut row = Row::new(
                Key::Recovered(item.entry.id),
                &item.entry.origin.remote_name,
            );
            row.line(format!(
                "{} {}",
                tr("Previously chosen name:"),
                item.entry.historical_destination.name
            ));
            match &item.entry.data {
                r::Data::ClosureUnproven { observed_bytes } => row.line(fmt(
                    "{bytes} observed. Quarantined: it is unknown whether writing has ended. Save and Discard are unavailable.",
                    &[("bytes", &size(*observed_bytes))],
                )),
                r::Data::Closed(data) => {
                    row.line(data_line(data));
                    if matches!(item.phase, r::EntryPhase::Available)
                        && matches!(scan.phase, r::ScanPhase::Ready)
                        && !scan.closing
                    {
                        row.name = Some(p::suggested_received_name(&item.entry.historical_destination.name));
                        row.button("Save to folder…", Action::SaveRecovered(item.entry.id), availability);
                        row.button("Discard received data", Action::DiscardRecovered(item.entry.id), availability);
                    }
                }
            }
            match item.phase {
                r::EntryPhase::Working { .. } => row.note("A disposition is in progress."),
                r::EntryPhase::Disposed { .. } => row.note("This kept file has been accounted for."),
                r::EntryPhase::Released => row.note("This review has ended. Review kept files again before choosing another action."),
                _ => {}
            }
            rows.push(row);
        }
    }
    for op in &view.snapshot.recovered.operations {
        let mut row = Row::new(Key::Recovery(op.id), tr("Kept-file operation"));
        match &op.phase {
            r::Phase::Publishing => {
                row.note(
                    "Saving received data. A committed file will stay saved if Stop is pressed.",
                );
                row.request(
                    "Stop",
                    p::Request::Recovery(r::Request::Stop { operation: op.id }),
                );
            }
            r::Phase::Cleaning { outcome, error, .. } => {
                row.line(recovered_outcome(outcome));
                row.note("Finishing cleanup.");
                row.retry_cleanup(
                    error.as_ref(),
                    p::Request::Recovery(r::Request::RetryCleanup { operation: op.id }),
                );
            }
            r::Phase::Finished(outcome) => row.line(recovered_outcome(outcome)),
        }
        rows.push(row);
    }
    for s in &view.snapshot.provider_settlements {
        let mut row = Row::new(Key::Provider(s.actor), tr("Provider cleanup"));
        if let p::ProfileFinalization::Unconfirmed { reason } = &s.profile {
            row.note("Local cleanup finished. Removal of the Bluetooth service registration is unconfirmed.");
            row.line(reason);
        } else {
            row.note("No Bluetooth service registration was made.");
        }
        row.request(
            "Dismiss",
            p::Request::AcknowledgeProvider {
                actor: s.actor,
                provider: s.provider.clone(),
            },
        );
        rows.push(row);
    }
    rows
}

fn transfer_row(t: &p::Transfer, view: &View, availability: Availability) -> Row {
    let title = match &t.file {
        p::File::Send(source) => &source.display_name,
        p::File::Receive { offer, .. } => &offer.remote_name,
    };
    let mut row = Row::new(Key::Transfer(t.request), title);
    row.line(format!("{} {}", tr("Remote device:"), t.device.address));
    let done = size(t.progress.transferred);
    row.line(match t.progress.total {
        Some(total) => fmt(
            "{done} transferred; advertised size {total}.",
            &[("done", &done), ("total", &size(total))],
        ),
        None => fmt("{done} transferred; size unknown.", &[("done", &done)]),
    });
    if t.exceeded_announced_size {
        row.note("The sender sent more than the size it announced, so the transfer was stopped.");
    }
    if t.receive_size_conflict {
        row.note("Reported size and observed data disagree. Completion remains unconfirmed.");
    }
    if let Some(data) = &t.received {
        row.line(data_line(data));
    }
    match &t.phase {
        p::Phase::Starting => {
            row.note("Preparing the transfer.");
            row.request("Stop", p::Request::StopStarting { request: t.request });
        }
        p::Phase::AwaitingApproval => {
            if let p::File::Receive { offer, .. } = &t.file {
                row.note("Incoming offer. Approve only the displayed file and filename.");
                row.name = Some(p::suggested_received_name(&offer.remote_name));
                if let Some(consent) = view
                    .snapshot
                    .receive
                    .as_ref()
                    .filter(|c| c.id == offer.consent && view.snapshot.receive_ready)
                {
                    row.button(
                        "Approve",
                        Action::Approve {
                            offer: offer.as_ref().clone(),
                            directory: consent.directory.clone(),
                        },
                        availability,
                    );
                }
                row.request(
                    "Refuse",
                    p::Request::Refuse {
                        offer: offer.as_ref().clone(),
                    },
                );
            }
        }
        p::Phase::Transferring | p::Phase::Publishing => {
            row.note(if matches!(t.phase, p::Phase::Publishing) {
                "Saving received data. A committed file will stay saved if Stop is pressed."
            } else {
                "Transfer in progress."
            });
            if let Some(transfer) = &t.identity {
                row.request(
                    "Stop",
                    p::Request::Stop {
                        transfer: transfer.clone(),
                    },
                );
            }
        }
        p::Phase::Stopping => row.note(if t.exceeded_announced_size {
            "Waiting for the actual transfer and cleanup result."
        } else {
            "Stop requested. Waiting for the actual transfer and cleanup result."
        }),
        p::Phase::Retaining { error, .. } | p::Phase::Keeping { error } => {
            row.note("Securing received data and finishing cleanup.");
            row.retry_cleanup(
                error.as_ref(),
                p::Request::RetryCleanup { request: t.request },
            );
        }
        p::Phase::Retained { .. } => {
            if let (Some(transfer), Some(data), p::File::Receive { offer, destination }) =
                (&t.identity, &t.received, &t.file)
            {
                row.note("Received data is kept here. Choose Save, Keep for later, or Discard explicitly.");
                row.name = Some(destination.as_ref().map_or_else(
                    || p::suggested_received_name(&offer.remote_name),
                    |d| d.name.clone(),
                ));
                if let Some(destination) = destination {
                    row.button(
                        "Save received data",
                        Action::Save {
                            transfer: transfer.clone(),
                            stage: data.stage.clone(),
                            directory: destination.directory.clone(),
                        },
                        availability,
                    );
                }
                row.request(
                    "Keep for later",
                    p::Request::KeepReceivedData {
                        transfer: transfer.clone(),
                        stage: data.stage.clone(),
                    },
                );
                row.request(
                    "Discard received data",
                    p::Request::DiscardReceivedData {
                        transfer: transfer.clone(),
                        stage: data.stage.clone(),
                    },
                );
            }
        }
        p::Phase::Cleaning { outcome, error } => {
            row.line(outcome_line(outcome));
            row.note("Finishing cleanup.");
            row.retry_cleanup(
                error.as_ref(),
                p::Request::RetryCleanup { request: t.request },
            );
        }
        p::Phase::Finished(outcome) => {
            row.line(outcome_line(outcome));
            row.request("Dismiss", p::Request::Acknowledge { request: t.request });
        }
    }
    row
}

pub(super) fn size(bytes: u64) -> String {
    seeddesk_app_services::regional::size(bytes)
}
fn data_line(data: &p::ReceivedData) -> String {
    let mut line = fmt(
        "{bytes} of received data.",
        &[("bytes", &size(data.stage.bytes))],
    );
    if let p::Completeness::Unconfirmed { reason } = &data.completeness {
        line.push(' ');
        line.push_str(tr("Full transfer unconfirmed."));
        line.push(' ');
        line.push_str(reason);
    }
    line
}
fn saved(
    bytes: u64,
    destination: &p::Destination,
    completeness: Option<&p::Completeness>,
) -> String {
    let mut line = format!(
        "{} {}",
        fmt("Saved {bytes} as:", &[("bytes", &size(bytes))]),
        destination.name
    );
    if matches!(completeness, Some(p::Completeness::Unconfirmed { .. })) {
        line.push(' ');
        line.push_str(tr("Full transfer unconfirmed."));
    }
    line
}
fn recovered_outcome(outcome: &r::Outcome) -> String {
    match outcome {
        r::Outcome::Saved {
            bytes,
            destination,
            completeness,
        } => saved(*bytes, destination, Some(completeness)),
        r::Outcome::Discarded { bytes, .. } => fmt(
            "Discarded {bytes} of received data.",
            &[("bytes", &size(*bytes))],
        ),
        r::Outcome::Retained { .. } => tr("Original received data remains kept.").into(),
    }
}
fn outcome_line(outcome: &p::Outcome) -> String {
    match outcome {
        p::Outcome::Sent { bytes } => fmt("Sent {bytes}.", &[("bytes", &size(*bytes))]),
        p::Outcome::SentReported {
            advertised_size,
            observed_transferred,
        } => fmt(
            "Provider reports sent. Last observed {done}; advertised {total}.",
            &[
                ("done", &size(*observed_transferred)),
                ("total", &size(*advertised_size)),
            ],
        ),
        p::Outcome::Received { bytes, destination } => saved(*bytes, destination, None),
        p::Outcome::SavedReceivedData {
            bytes,
            destination,
            completeness,
        } => saved(*bytes, destination, Some(completeness)),
        p::Outcome::DiscardedReceivedData { bytes, .. } => fmt(
            "Discarded {bytes} of received data.",
            &[("bytes", &size(*bytes))],
        ),
        p::Outcome::KeptReceivedData { data, .. } => fmt(
            "{bytes} kept for later. Cleanup may still be finishing.",
            &[("bytes", &size(data.stage.bytes))],
        ),
        p::Outcome::Cancelled { transferred } => fmt(
            "Stopped after {bytes} observed.",
            &[("bytes", &size(*transferred))],
        ),
        p::Outcome::Failed { reason, .. } => match reason {
            p::Failure::Provider(detail) | p::Failure::Publication(detail) => {
                format!("{} {detail}", tr("The operation failed."))
            }
            p::Failure::DestinationExists => {
                tr("That name already exists. Choose another name; nothing was overwritten.").into()
            }
            p::Failure::ProviderLost => {
                tr("Bluetooth provider lost. Cleanup may need attention.").into()
            }
            p::Failure::Refused => tr("The operation was refused.").into(),
            p::Failure::InvalidProgress => {
                tr("The provider reported inconsistent progress.").into()
            }
            p::Failure::PublishedUnexpectedSize {
                destination,
                actual,
                ..
            } => saved(
                *actual,
                destination,
                Some(&p::Completeness::Unconfirmed {
                    reason: String::new(),
                }),
            ),
        },
    }
}
