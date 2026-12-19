use super::*;
use crate::portal_trash::{
    self as trash, Actor, Call, Finished, Notice, NoticeKind, Operation, Refusal, Reply,
};

const HELPER_POLL_MICROS: u64 = 1_000_000;

trait HelperProbe {
    fn poll(&mut self) -> Option<Vec<trash::reaper::Helper>>;
}

impl HelperProbe for trash::reaper::Batch {
    fn poll(&mut self) -> Option<Vec<trash::reaper::Helper>> {
        trash::reaper::Batch::poll(self)
    }
}

struct HelperObserver<P> {
    batch: Option<P>,
    remaining_micros: u64,
}

impl<P> Default for HelperObserver<P> {
    fn default() -> Self {
        Self {
            batch: None,
            remaining_micros: 0,
        }
    }
}

thread_local! {
    // Only the leases migrate. A new generation observes their authenticated
    // helper births afresh; an unfinished observation supplies no authority.
    static HELPER_OBSERVER: RefCell<HelperObserver<trash::reaper::Batch>> =
        RefCell::new(HelperObserver::default());
}

fn poll_helper_observer<P: HelperProbe>(
    observer: &mut HelperObserver<P>,
    helpers: Vec<trash::reaper::Helper>,
    elapsed_micros: u64,
    mut start: impl FnMut(Vec<trash::reaper::Helper>) -> io::Result<P>,
) -> Option<Vec<trash::reaper::Helper>> {
    observer.remaining_micros = observer.remaining_micros.saturating_sub(elapsed_micros);
    if let Some(ended) = observer.batch.as_mut().and_then(HelperProbe::poll) {
        observer.batch = None;
        observer.remaining_micros = if helpers.is_empty() {
            0
        } else {
            HELPER_POLL_MICROS
        };
        return Some(ended);
    }
    if helpers.is_empty() && observer.batch.is_none() {
        observer.remaining_micros = 0;
    } else if observer.remaining_micros == 0 {
        if observer.batch.is_none() {
            observer.batch = start(helpers).ok();
        }
        // A refused or blocked inspection does not create a busy retry loop.
        observer.remaining_micros = HELPER_POLL_MICROS;
    }
    None
}

pub(super) fn poll_trash_helpers(state: &mut DesktopState, elapsed_micros: u64) -> DesktopAction {
    let helpers = generation_state(state)
        .portal_trash
        .closed_helpers()
        .into_iter()
        .map(|(pid, start_ticks)| trash::reaper::Helper { pid, start_ticks })
        .collect();
    let ended = HELPER_OBSERVER.with(|observer| {
        poll_helper_observer(
            &mut observer.borrow_mut(),
            helpers,
            elapsed_micros,
            |helpers| {
                // Unit fixtures inject their observation answers below. Their
                // synthetic process numbers must never probe real host processes.
                if cfg!(test) {
                    Err(io::ErrorKind::WouldBlock.into())
                } else {
                    trash::reaper::start(helpers)
                }
            },
        )
    });
    retire_ended_trash_helpers(state, ended.unwrap_or_default())
}

fn retire_ended_trash_helpers(
    state: &mut DesktopState,
    ended: Vec<trash::reaper::Helper>,
) -> DesktopAction {
    if ended.is_empty() {
        return DesktopAction::None;
    }
    let mut generation = owned_generation_state(state);
    let mut actions = Vec::new();
    let mut uncertain = false;
    for helper in ended {
        let retired = generation
            .portal_trash
            .helper_ended(helper.pid, helper.start_ticks);
        uncertain |= retired.uncertain;
        actions.extend(
            retired
                .watches
                .into_iter()
                .map(|watch| reply(watch, Reply::Revoked, false)),
        );
    }
    write_generation_state(state, generation);
    if uncertain {
        report_operational_notice(
            state,
            ui_text("Check this file before trying again"),
            ui_text("The application stopped before SeedDesk could confirm the move. Check the original folder and Trash before trying again; SeedDesk will not repeat the move automatically."),
            None,
        );
    }
    desktop_actions(actions)
}

pub(super) fn trash_helper_wake_pending(state: &DesktopState) -> bool {
    !generation_state(state)
        .portal_trash
        .closed_helpers()
        .is_empty()
        || HELPER_OBSERVER.with(|observer| observer.borrow().batch.is_some())
}

pub(super) fn schedule_trash_helper_wake(state: &mut DesktopState) {
    let closed = !generation_state(state)
        .portal_trash
        .closed_helpers()
        .is_empty();
    let observing = HELPER_OBSERVER.with(|observer| observer.borrow().batch.is_some());
    if closed || observing {
        request_wake(state, HELPER_POLL_MICROS);
    }
}

fn reply(request: u64, value: Reply, retained: bool) -> DesktopAction {
    let body = serde_json::to_vec(&value).expect("typed Trash policy reply");
    if retained {
        DesktopAction::SendDesktopServiceEvent { request, body }
    } else {
        DesktopAction::AnswerDesktopServiceRequest { request, body }
    }
}

pub(super) fn revoke_trash_work(
    generation: &mut GenerationState,
    application: Option<(&str, DesktopApplicationInstance)>,
) -> Vec<DesktopAction> {
    generation
        .portal_trash
        .revoke(application)
        .into_iter()
        .map(|request| reply(request, Reply::Revoked, true))
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_trash_service_request(
    state: &mut DesktopState,
    request: u64,
    application: String,
    instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let refused = |reason| reply(request, Reply::Refused { reason }, false);
    let Ok(call) = Call::decode(&body) else {
        return refused(Refusal::InvalidArgument);
    };
    if descriptor
        || call.service != trash::SERVICE
        || call.version != trash::VERSION
        || !origin.is_bounded()
    {
        return refused(Refusal::InvalidArgument);
    }
    let Some(actor) = Actor::from_origin(application, instance, &origin) else {
        return refused(Refusal::CallerGone);
    };
    let mut generation = owned_generation_state(state);
    if !generation.portal_trash.valid() {
        return refused(Refusal::InvalidState);
    }
    let available = !generation.locked() && generation.authentication.is_none();
    let mut finished: Option<Finished> = None;
    let action = match call.operation {
        Operation::Configuration => {
            if origin.delegated.is_none() {
                refused(Refusal::InvalidArgument)
            } else if !available {
                refused(Refusal::Locked)
            } else {
                match trash_storage_configuration(session_home(), generation.clock) {
                    Ok(context) => reply(request, Reply::Configuration { context }, false),
                    Err(reason) => refused(reason),
                }
            }
        }
        Operation::Begin { operation } => match generation
            .portal_trash
            .begin(actor, operation, request, available)
        {
            Ok(lease) => reply(request, Reply::Begun { lease }, true),
            Err(reason) => refused(reason),
        },
        Operation::Commit { lease } => {
            match generation.portal_trash.commit(&actor, lease, available) {
                Ok(()) => reply(request, Reply::Accepted, false),
                Err(reason) => refused(reason),
            }
        }
        Operation::Finish {
            lease,
            completion,
            notice,
        } => match generation
            .portal_trash
            .finish(&actor, lease, completion, notice)
        {
            Ok(value) => {
                finished = Some(value);
                reply(request, Reply::Finished, false)
            }
            Err(reason) => refused(reason),
        },
        Operation::FinishUnbegun { operation } => {
            match generation.portal_trash.finish_unbegun(&actor, operation) {
                Ok(value) => {
                    finished = Some(value);
                    reply(request, Reply::Finished, false)
                }
                Err(reason) => refused(reason),
            }
        }
    };
    write_generation_state(state, generation);
    if let Some(finished) = finished {
        if let Some(notice) = finished.notice {
            report_trash_notice(state, notice);
        }
        if let Some(watch) = finished.watch {
            return desktop_actions([action, reply(watch, Reply::Finished, false)]);
        }
    }
    action
}

fn trash_storage_configuration(
    home: Option<&Path>,
    clock: Option<WallClockTime>,
) -> Result<trash::StorageConfiguration, Refusal> {
    let home = home
        .filter(|home| home.is_absolute())
        .ok_or(Refusal::InvalidState)?;
    let clock = clock.ok_or(Refusal::InvalidState)?;
    // Registered applications receive the broker's home in a cleared
    // environment, with no configured XDG_DATA_HOME. Its standard default is
    // shared with native Trash. A helper cannot substitute its own environment.
    let context = trash::StorageConfiguration {
        data_home: home.join(".local/share").as_os_str().as_bytes().to_vec(),
        // SAFETY: the generation is the broker's account child; getuid reads
        // its credentials without filesystem access or a blocking operation.
        uid: unsafe { libc::getuid() },
        deletion_date: format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            clock.year, clock.month, clock.day, clock.hour, clock.minute, clock.second
        ),
    };
    context.context()?;
    Ok(context)
}

fn report_trash_notice(state: &mut DesktopState, notice: Notice) {
    use trash::FailureReason;
    let (heading, explanation) = match notice.kind {
        NoticeKind::Durability => ("trash.notice.moved.title", "trash.notice.moved.detail"),
        NoticeKind::Recovery => ("trash.notice.recovery.title", "trash.notice.recovery.detail"),
        NoticeKind::Failure(FailureReason::Unsupported) => ("This file cannot be moved to Trash here", "Use the application's file browser to manage this file. SeedDesk can move only supported local files through this interface."),
        NoticeKind::Failure(FailureReason::Caller) => ("The application could not move the file to Trash", "The application's identity or filesystem view could not be verified. Reopen the application from SeedDesk and check the file before trying again."),
        NoticeKind::Failure(FailureReason::UnsafeStorage) => ("The file's storage could not be checked", "Check the containing folder and its permissions before trying again. SeedDesk did not confirm a move to Trash."),
        NoticeKind::Failure(FailureReason::Io) => ("The file could not be moved to Trash", "Check free space and folder permissions, then check the file before trying again. SeedDesk did not confirm a move to Trash."),
    };
    let attention = matches!(notice.kind, NoticeKind::Durability | NoticeKind::Recovery);
    let text = |key: &str| {
        if attention {
            ui_format(key, &[])
        } else {
            ui_text(key)
        }
    };
    let mut body = text(explanation);
    // These are bounded display labels, never new path authority. Escape raw
    // bytes and controls so a filename cannot impersonate another notice line.
    use std::os::unix::ffi::OsStringExt;
    for (label, bytes) in [
        ("trash.notice.original", Some(notice.original)),
        ("trash.notice.payload", notice.trash),
    ] {
        if let Some(bytes) = bytes.filter(|bytes| !bytes.is_empty()) {
            let raw = std::ffi::OsString::from_vec(bytes);
            let rendered = format!("{raw:?}");
            let mut short: String = rendered.chars().take(700).collect();
            if rendered.chars().count() > 700 {
                short.push('…');
            }
            body.push_str(&format!(" · {}: {short}", ui_format(label, &[])));
        } else if attention {
            body.push_str(&format!(
                " · {}: {}",
                ui_format(label, &[]),
                ui_format("trash.notice.location_unavailable", &[])
            ));
        }
    }
    report_operational_notice(state, text(heading), body, None);
}

#[cfg(test)]
#[path = "trash_policy/tests.rs"]
mod tests;
