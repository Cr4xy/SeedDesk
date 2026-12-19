//! File-open requests for this running Notepad, over the desktop's authenticated
//! application service. Connecting happens off the window thread; the service
//! descriptor wakes the window when a request arrives.

use seeddesk_app_services::desktop_service::{self, Subscription};
use seeddesk_app_storage::saved::ReadTask;
use seeddesk_app_window::shell::calloop::{
    generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};
use std::{
    ffi::OsString,
    os::fd::AsFd,
    os::unix::ffi::OsStringExt,
    path::PathBuf,
    time::{Duration, Instant},
};

const REQUEST: &[u8] =
    br#"{"operation":"subscribe","service":"app_activation","version":1,"open_path":true}"#;
const RETRY: Duration = Duration::from_secs(1);

#[derive(serde::Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Open {
        version: u32,
        path: Vec<u8>,
    },
    #[serde(other)]
    Other,
}

pub(super) fn path_from(body: &[u8]) -> Option<PathBuf> {
    let Event::Open { version: 1, path } = serde_json::from_slice(body).ok()? else {
        return None;
    };
    if path.is_empty() || path.len() > 4096 || path[0] != b'/' || path.contains(&0) {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(path)))
}

#[derive(Default)]
pub(super) struct Listener {
    connecting: Option<ReadTask<Subscription>>,
    connection: Option<Subscription>,
    retry_at: Option<Instant>,
    source: Option<RegistrationToken>,
}

impl Listener {
    pub(super) fn start(now: Instant) -> Self {
        let mut listener = Self::default();
        listener.connect(now);
        listener
    }

    fn connect(&mut self, now: Instant) {
        self.connecting = ReadTask::start(|| desktop_service::subscribe(REQUEST)).ok();
        self.retry_at = Some(now + RETRY);
    }

    pub(super) fn wait(&self, now: Instant) -> Option<Duration> {
        if self.connecting.is_some() {
            Some(super::TICK)
        } else if self.connection.is_none() {
            self.retry_at.map(|at| at.saturating_duration_since(now))
        } else {
            None
        }
    }

    pub(super) fn poll<D: 'static>(
        &mut self,
        now: Instant,
        handle: &LoopHandle<'static, D>,
    ) -> Vec<PathBuf> {
        if let Some(answer) = self.connecting.as_ref().and_then(ReadTask::poll) {
            self.connecting = None;
            self.connection = answer.ok();
            self.retry_at = Some(now + RETRY);
            if let Some(connection) = &self.connection {
                // Keep one readiness registration for exactly this connection.
                // poll below consumes its packets before the next dispatch.
                self.source = connection.as_fd().try_clone_to_owned().ok().and_then(|fd| {
                    handle
                        .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, _| {
                            Ok(PostAction::Continue)
                        })
                        .ok()
                });
                if self.source.is_none() {
                    self.connection = None;
                }
            }
        }
        let mut paths = Vec::new();
        if let Some(connection) = self.connection.as_mut() {
            // Bound one turn even if many file requests arrived together.
            for _ in 0..16 {
                match connection.try_next_message() {
                    Ok(Some(body)) => paths.extend(path_from(body)),
                    Ok(None) => break,
                    Err(_) => {
                        if let Some(source) = self.source.take() {
                            handle.remove(source);
                        }
                        self.connection = None;
                        self.retry_at = Some(now + RETRY);
                        break;
                    }
                }
            }
        }
        if self.connection.is_none()
            && self.connecting.is_none()
            && self.retry_at.is_none_or(|at| now >= at)
        {
            self.connect(now);
        }
        paths
    }
}
