use seeddesk_app_services::camera_portal::{
    decode_camera, encode_camera, CameraError, CameraPermission, CameraPersistenceStatus,
    CameraSettingsCommand, CameraSettingsReply, CameraSettingsRequest, CameraSettingsResult,
    CameraSnapshot,
};
use seeddesk_app_services::desktop_service::{
    self, NoAnswer, SubscriptionError, SubscriptionToken,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Unreachable,
    Unconfirmed,
    InvalidReply,
    Refused(CameraError),
}

pub(crate) fn needs_confirmation(command: &CameraSettingsCommand) -> bool {
    matches!(
        command,
        CameraSettingsCommand::SetPermission { .. } | CameraSettingsCommand::Forget { .. }
    )
}

fn request(command: &CameraSettingsCommand) -> Result<Vec<u8>, Failure> {
    let request = CameraSettingsRequest::new(command.clone());
    if !request.validate() {
        return Err(Failure::Refused(CameraError::InvalidArgument));
    }
    encode_camera(&request).map_err(Failure::Refused)
}

fn decode(bytes: &[u8]) -> Result<CameraSettingsResult, Failure> {
    let reply: CameraSettingsReply = decode_camera(bytes).map_err(|_| Failure::InvalidReply)?;
    if !reply.validate() {
        return Err(Failure::InvalidReply);
    }
    Ok(reply.result)
}

fn no_answer(error: NoAnswer) -> Failure {
    match error {
        NoAnswer::StillWorking(_) => Failure::Unconfirmed,
        NoAnswer::Unreachable(_) => Failure::Unreachable,
    }
}

fn subscription_error(error: SubscriptionError) -> Failure {
    match error {
        SubscriptionError::Request(error) => no_answer(error),
        SubscriptionError::InvalidMessage => Failure::InvalidReply,
        // The local choice may already have committed when the terminal answer
        // was lost. Neither cancellation nor a later read is a write receipt.
        SubscriptionError::Cancelled | SubscriptionError::Disconnected => Failure::Unconfirmed,
    }
}

/// Only read-only Snapshot and immediate permission-reducing Stop use a call.
pub(crate) fn call(command: &CameraSettingsCommand) -> Result<CameraSnapshot, Failure> {
    call_using(command, desktop_service::call_for_answer)
}

pub(crate) fn call_using(
    command: &CameraSettingsCommand,
    send: impl FnOnce(&[u8]) -> Result<Vec<u8>, NoAnswer>,
) -> Result<CameraSnapshot, Failure> {
    if needs_confirmation(command) {
        return Err(Failure::InvalidReply);
    }
    let body = request(command)?;
    let result = decode(&send(&body).map_err(|error| {
        if matches!(command, CameraSettingsCommand::Snapshot) {
            no_answer(error)
        } else {
            // The finite transport also classifies malformed/lost replies as
            // unreachable. That cannot prove an already-sent Stop did nothing.
            Failure::Unconfirmed
        }
    })?)?;
    terminal(command, result)
}

/// One authenticated registration owns Pending and the exact terminal receipt.
/// No command, timeout, cancellation or malformed answer is ever retried.
pub(crate) fn confirm(
    command: &CameraSettingsCommand,
    token: SubscriptionToken,
    pending: impl FnMut(&CameraSnapshot) -> bool,
) -> Result<CameraSnapshot, Failure> {
    confirm_using(
        command,
        |body| token.subscribe(body).map_err(subscription_error),
        |subscription| {
            subscription
                .next_message()
                .map(<[u8]>::to_vec)
                .map_err(subscription_error)
        },
        pending,
    )
}

pub(super) fn confirm_using<S>(
    command: &CameraSettingsCommand,
    send: impl FnOnce(&[u8]) -> Result<S, Failure>,
    mut next: impl FnMut(&mut S) -> Result<Vec<u8>, Failure>,
    mut pending: impl FnMut(&CameraSnapshot) -> bool,
) -> Result<CameraSnapshot, Failure> {
    if !needs_confirmation(command) {
        return Err(Failure::InvalidReply);
    }
    let body = request(command)?;
    let mut subscription = send(&body)?;
    let snapshot = match decode(&next(&mut subscription)?)? {
        CameraSettingsResult::Pending { snapshot } => snapshot,
        CameraSettingsResult::Refused { reason } => return Err(Failure::Refused(reason)),
        _ => return Err(Failure::InvalidReply),
    };
    if !pending(&snapshot) {
        return Err(Failure::Unconfirmed);
    }
    // Read at most the prescribed two messages. A repeated Pending, Snapshot
    // or a terminal result for another command cannot become success.
    let changed = terminal(command, decode(&next(&mut subscription)?)?)?;
    if changed.revision <= snapshot.revision
        || changed.persistence != CameraPersistenceStatus::Saved
    {
        return Err(Failure::InvalidReply);
    }
    Ok(changed)
}

fn terminal(
    command: &CameraSettingsCommand,
    result: CameraSettingsResult,
) -> Result<CameraSnapshot, Failure> {
    let snapshot = match (result, command) {
        (CameraSettingsResult::Refused { reason }, _) => return Err(Failure::Refused(reason)),
        (CameraSettingsResult::Snapshot { snapshot }, CameraSettingsCommand::Snapshot)
        | (
            CameraSettingsResult::Changed { snapshot },
            CameraSettingsCommand::SetPermission { .. }
            | CameraSettingsCommand::Forget { .. }
            | CameraSettingsCommand::Stop { .. },
        ) => snapshot,
        _ => return Err(Failure::InvalidReply),
    };
    let confirmed = match command {
        CameraSettingsCommand::Snapshot => true,
        CameraSettingsCommand::SetPermission {
            principal,
            permission,
        } => {
            snapshot
                .entries
                .iter()
                .find(|entry| entry.principal == *principal)
                .map_or(CameraPermission::Ask, |entry| entry.permission)
                == *permission
        }
        CameraSettingsCommand::Forget { principal } => !snapshot
            .entries
            .iter()
            .any(|entry| entry.principal == *principal),
        CameraSettingsCommand::Stop { grant } => {
            !snapshot.grants.iter().any(|entry| entry.id == *grant)
        }
    };
    if !confirmed {
        return Err(Failure::InvalidReply);
    }
    Ok(snapshot)
}
