use super::super::{
    limits::{
        CANDIDATE_MANAGER_RESPONSE_READ_RETRIES, MANAGER_ACTION_TIMEOUT,
        MANAGER_EVENTS_PER_FEED_MESSAGE,
    },
    model::ManagerFeedMessage,
};
use crate::events::mpsc;
use anyhow::{bail, Context, Result};
use seeddesk_core::unix_socket::connect_with_timeout as connect_unix_with_timeout;
use seeddesk_workflow::merge_manager_protocol::{
    ManagerRequest, ManagerResponse, MAX_MERGE_MANAGER_MESSAGE_BYTES,
    MERGE_MANAGER_CAPACITY_ERROR_MESSAGE, MERGE_MANAGER_PROTOCOL_VERSION,
};
use std::{
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

pub fn manager_ping(socket_path: &Path) -> Result<()> {
    let stream = connect_unix_with_timeout(socket_path, MANAGER_ACTION_TIMEOUT)
        .with_context(|| format!("connect merge manager at {}", socket_path.display()))?;
    stream.set_read_timeout(Some(crate::host_pressure::dilated(MANAGER_ACTION_TIMEOUT)))?;
    stream.set_write_timeout(Some(crate::host_pressure::dilated(MANAGER_ACTION_TIMEOUT)))?;
    manager_ping_connected(stream)
}

pub fn manager_ping_connected(mut stream: UnixStream) -> Result<()> {
    // A saturated manager sends this one distinguished response immediately
    // and closes without consuming the Ping. Its close can race our write and
    // surface as BrokenPipe/ConnectionReset even though the complete response
    // is already queued. Always drain the peer after a write failure, but only
    // let the exact capacity sentinel override that failure.
    let write_result = write_manager_request(&mut stream, &ManagerRequest::Ping);
    let response_result = read_manager_response(&mut BufReader::new(stream));
    if matches!(
        &response_result,
        Ok(ManagerResponse::Error { message })
            if message == MERGE_MANAGER_CAPACITY_ERROR_MESSAGE
    ) {
        return Ok(());
    }
    write_result.context("write merge manager health ping")?;
    match response_result? {
        ManagerResponse::Pong {
            protocol_version, ..
        } if protocol_version == MERGE_MANAGER_PROTOCOL_VERSION => Ok(()),
        ManagerResponse::Pong {
            protocol_version, ..
        } => bail!(
            "merge manager protocol is {protocol_version}, expected {MERGE_MANAGER_PROTOCOL_VERSION}"
        ),
        response => bail!("merge manager returned {response:?} to ping"),
    }
}

pub fn manager_subscription_loop(path: &Path, sender: &mpsc::SyncSender<ManagerFeedMessage>) {
    loop {
        match manager_round_trip(path, &ManagerRequest::Snapshot) {
            Ok(snapshot_response) => {
                let after_event_id = match &snapshot_response {
                    ManagerResponse::Snapshot { snapshot } => {
                        snapshot.oldest_event_id.map(|id| id.saturating_sub(1))
                    }
                    _ => None,
                };
                if sender
                    .send(ManagerFeedMessage::Payload(snapshot_response))
                    .is_err()
                {
                    return;
                }
                if let Err(error) = stream_manager_events(path, after_event_id, sender) {
                    if sender
                        .send(ManagerFeedMessage::Offline(format!(
                            "merge manager event stream: {error:#}"
                        )))
                        .is_err()
                    {
                        return;
                    }
                }
            }
            Err(error) => {
                if sender
                    .send(ManagerFeedMessage::Offline(format!(
                        "connect {}: {error:#}",
                        path.display()
                    )))
                    .is_err()
                {
                    return;
                }
            }
        }
        // A manager coming back binds its socket beside the old one, which
        // its directory announces; one that refused is asked again after a
        // while.
        let again = seeddesk_wait::Once::after(MANAGER_RECONNECT_INTERVAL);
        match path.parent().map(seeddesk_wait::Changes::of) {
            Some(Ok(changes)) => {
                let _ = changes.wait(&again);
            }
            _ => {
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt without the manager's directory nothing announces it
                // coming back; it is asked again after a while
                let _ = seeddesk_wait::pause(&again);
            }
        }
    }
}

const MANAGER_RECONNECT_INTERVAL: Duration = Duration::from_secs(2);

pub fn stream_manager_events(
    socket_path: &Path,
    after_event_id: Option<u64>,
    sender: &mpsc::SyncSender<ManagerFeedMessage>,
) -> Result<()> {
    let mut stream = connect_unix_with_timeout(socket_path, MANAGER_ACTION_TIMEOUT)
        .with_context(|| format!("connect merge manager at {}", socket_path.display()))?;
    write_manager_request(&mut stream, &ManagerRequest::Subscribe { after_event_id })?;
    let mut reader = BufReader::new(stream);
    let mut response = read_manager_response(&mut reader)?;
    loop {
        let (message, read_past) = manager_feed_message(&mut reader, response)?;
        if sender.send(message).is_err() {
            return Ok(());
        }
        response = match read_past {
            Some(response) => response,
            None => read_manager_response(&mut reader)?,
        };
    }
}

/// Batches `first` with any complete frames already in `reader`'s buffer up to
/// `MANAGER_EVENTS_PER_FEED_MESSAGE` without blocking for more, so replay bursts coalesce while
/// live events ship immediately. Returns any extra decoded frame that could not join.
pub fn manager_feed_message<R: io::Read>(
    reader: &mut BufReader<R>,
    first: ManagerResponse,
) -> Result<(ManagerFeedMessage, Option<ManagerResponse>)> {
    let ManagerResponse::Event { event } = first else {
        return Ok((ManagerFeedMessage::Payload(first), None));
    };
    let mut events = vec![event];
    while events.len() < MANAGER_EVENTS_PER_FEED_MESSAGE && reader.buffer().contains(&b'\n') {
        match read_manager_response(reader)? {
            ManagerResponse::Event { event } => events.push(event),
            response => return Ok((ManagerFeedMessage::Events(events), Some(response))),
        }
    }
    Ok((ManagerFeedMessage::Events(events), None))
}

pub fn write_manager_request(stream: &mut UnixStream, request: &ManagerRequest) -> Result<()> {
    serde_json::to_writer(&mut *stream, request).context("encode merge manager request")?;
    stream.write_all(b"\n")?;
    stream.flush().context("flush merge manager request")
}

pub fn read_manager_response(reader: &mut impl BufRead) -> Result<ManagerResponse> {
    read_manager_response_with_retries(reader, 0)
}

pub(in crate::manager) fn read_manager_response_with_retries(
    reader: &mut impl BufRead,
    mut temporary_read_retries: usize,
) -> Result<ManagerResponse> {
    let mut bytes = Vec::new();
    loop {
        // Preserve partial bytes across read timeouts because snapshots can be arbitrarily large.
        let read_result = reader.read_until(b'\n', &mut bytes);
        match read_result {
            Ok(_) => break,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) && temporary_read_retries > 0 =>
            {
                temporary_read_retries -= 1;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the merge manager did not answer in time",
                ))
                .context("read merge manager response");
            }
            Err(error) => return Err(error).context("read merge manager response"),
        }
    }
    if !bytes.ends_with(b"\n") {
        bail!("merge manager response was not newline terminated");
    }
    let response = serde_json::from_slice(&bytes).context("decode merge manager response")?;
    if !matches!(response, ManagerResponse::Snapshot { .. })
        && bytes.len() > MAX_MERGE_MANAGER_MESSAGE_BYTES
    {
        bail!("merge manager response exceeded its protocol limit");
    }
    Ok(response)
}

fn manager_raw_round_trip_with_read_retries(
    socket_path: &Path,
    request: &ManagerRequest,
    temporary_read_retries: usize,
) -> Result<ManagerResponse> {
    let mut stream = connect_unix_with_timeout(socket_path, MANAGER_ACTION_TIMEOUT)
        .with_context(|| format!("connect merge manager at {}", socket_path.display()))?;
    stream.set_read_timeout(Some(crate::host_pressure::dilated(MANAGER_ACTION_TIMEOUT)))?;
    stream.set_write_timeout(Some(crate::host_pressure::dilated(MANAGER_ACTION_TIMEOUT)))?;
    write_manager_request(&mut stream, request)?;
    read_manager_response_with_retries(&mut BufReader::new(stream), temporary_read_retries)
}

pub fn manager_round_trip(socket_path: &Path, request: &ManagerRequest) -> Result<ManagerResponse> {
    manager_round_trip_with_read_retries(socket_path, request, 0)
}

fn manager_round_trip_with_read_retries(
    socket_path: &Path,
    request: &ManagerRequest,
    temporary_read_retries: usize,
) -> Result<ManagerResponse> {
    let response =
        manager_raw_round_trip_with_read_retries(socket_path, request, temporary_read_retries)?;
    if let ManagerResponse::Error { message } = &response {
        bail!("merge manager rejected action: {message}");
    }
    Ok(response)
}

pub(super) fn candidate_manager_round_trip(
    socket_path: &Path,
    request: &ManagerRequest,
) -> Result<ManagerResponse> {
    manager_round_trip_with_read_retries(
        socket_path,
        request,
        CANDIDATE_MANAGER_RESPONSE_READ_RETRIES,
    )
}
