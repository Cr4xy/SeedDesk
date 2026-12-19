//! One cancellable desktop exchange, independent of ordered durable saves.
use super::*;
use smithay_client_toolkit::reexports::calloop::ping::{make_ping, Ping};
use std::sync::{Condvar, Mutex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DirectoryOrigin {
    Worktree {
        chat: String,
        path: PathBuf,
    },
    Backup {
        sequence: u64,
        saved: PathBuf,
        path: PathBuf,
    },
}
impl DirectoryOrigin {
    fn path(&self) -> &Path {
        match self {
            Self::Worktree { path, .. } | Self::Backup { path, .. } => path,
        }
    }
}

#[derive(Debug)]
pub(crate) struct DirectoryRequest {
    pub(super) serial: u64,
    pub(super) origin: DirectoryOrigin,
    pub(super) cancelled: Arc<AtomicBool>,
}
#[derive(Debug)]
pub(crate) struct DirectoryResult {
    pub(super) request: DirectoryRequest,
    pub(super) outcome: Result<()>,
}
#[derive(Default)]
struct Inbox {
    pending: Option<DirectoryRequest>,
    closed: bool,
}
pub(crate) struct DirectoryIntake(Arc<(Mutex<Inbox>, Condvar)>);
impl DirectoryIntake {
    fn next(&self) -> Option<DirectoryRequest> {
        let (lock, ready) = &*self.0;
        let mut inbox = lock.lock().unwrap();
        while !inbox.closed && inbox.pending.is_none() {
            inbox = ready.wait(inbox).unwrap();
        }
        if inbox.closed {
            None
        } else {
            inbox.pending.take()
        }
    }
    #[cfg(test)]
    pub(super) fn take_pending(&self) -> Option<DirectoryRequest> {
        self.0 .0.lock().unwrap().pending.take()
    }
}

pub(super) struct DirectoryOpener {
    inbox: Arc<(Mutex<Inbox>, Condvar)>,
    results: Receiver<DirectoryResult>,
    serial: u64,
    latest: Option<(u64, DirectoryOrigin, Arc<AtomicBool>)>,
}
impl Drop for DirectoryOpener {
    fn drop(&mut self) {
        self.cancel();
        self.inbox.0.lock().unwrap().closed = true;
        self.inbox.1.notify_one();
    }
}
impl DirectoryOpener {
    pub(super) fn connect(
        event_loop: &EventLoop<'static, Mutator>,
    ) -> Result<(
        Self,
        runtime::OperationEnds<DirectoryIntake, DirectoryResult>,
        Ping,
    )> {
        let (ping, source) = make_ping()?;
        event_loop
            .handle()
            .insert_source(source, |_, _, window| window.poll_directory_open())
            .map_err(|error| anyhow::anyhow!("register folder-opening completion: {error}"))?;
        let (results, receiver) = mpsc::sync_channel(2);
        let inbox = Arc::new((Mutex::new(Inbox::default()), Condvar::new()));
        Ok((
            Self {
                inbox: inbox.clone(),
                results: receiver,
                serial: 0,
                latest: None,
            },
            runtime::OperationEnds {
                requests: DirectoryIntake(inbox),
                results,
            },
            ping,
        ))
    }
    fn submit(&mut self, origin: DirectoryOrigin) {
        if let Some((_, _, cancel)) = self.latest.take() {
            cancel.store(true, Ordering::Release);
        }
        self.serial = self
            .serial
            .checked_add(1)
            .expect("folder-opening serial exhausted");
        let cancelled = Arc::new(AtomicBool::new(false));
        self.latest = Some((self.serial, origin.clone(), cancelled.clone()));
        let mut inbox = self.inbox.0.lock().unwrap();
        if let Some(previous) = inbox.pending.replace(DirectoryRequest {
            serial: self.serial,
            origin,
            cancelled,
        }) {
            previous.cancelled.store(true, Ordering::Release);
        }
        self.inbox.1.notify_one();
    }
    pub(super) fn cancel(&mut self) {
        if let Some((_, _, cancel)) = self.latest.take() {
            cancel.store(true, Ordering::Release);
        }
        let mut inbox = self.inbox.0.lock().unwrap();
        if let Some(request) = inbox.pending.take() {
            request.cancelled.store(true, Ordering::Release);
        }
        self.inbox.1.notify_one();
    }
    fn take_result(&mut self) -> Option<DirectoryResult> {
        while let Ok(result) = self.results.try_recv() {
            if self
                .latest
                .as_ref()
                .is_some_and(|(serial, _, _)| *serial == result.request.serial)
            {
                self.latest = None;
                return Some(result);
            }
        }
        None
    }
    pub(super) fn worktree_busy(&self, chat: &str, path: &Path) -> bool {
        self.latest.as_ref().is_some_and(|(_, origin, _)| matches!(origin,
            DirectoryOrigin::Worktree {chat:target,path:target_path} if target == chat && target_path == path))
    }
}

pub(super) fn start(
    ends: runtime::OperationEnds<DirectoryIntake, DirectoryResult>,
    ping: Ping,
) -> Result<()> {
    thread::Builder::new().name("mutator-open-folder".into()).spawn(move || {
        while let Some(request) = ends.requests.next() {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                auxiliary::open_directory_in_file_explorer_cancellable(request.origin.path(), &request.cancelled)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("The folder-opening worker stopped during its exchange; the launch is unconfirmed.")));
            if ends.results.send(DirectoryResult {request,outcome}).is_err() { break; }
            ping.ping();
        }
    }).context("start folder-opening worker")?;
    Ok(())
}

impl Mutator {
    pub(super) fn enqueue_directory_open(&mut self, origin: DirectoryOrigin) {
        if let Some((_, previous, _)) = &self.workers.directory_open.latest {
            if previous != &origin {
                if let DirectoryOrigin::Backup {
                    sequence, saved, ..
                } = previous
                {
                    if self.backup.sequence == *sequence {
                        if let BackupStatus::Saved { path, opening, .. } = &mut self.settings.backup
                        {
                            if path == saved {
                                *opening = false;
                            }
                        }
                    }
                }
            }
        }
        self.workers.directory_open.submit(origin);
        self.frames.invalidate();
    }
    pub(super) fn cancel_directory_open(&mut self) {
        self.workers.directory_open.cancel();
        if let BackupStatus::Saved { opening, .. } = &mut self.settings.backup {
            *opening = false;
        }
    }
    pub(super) fn poll_directory_open(&mut self) {
        let Some(result) = self.workers.directory_open.take_result() else {
            return;
        };
        match result.request.origin {
            DirectoryOrigin::Worktree { chat, path } => {
                if let Some(index) = self
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == chat && entry.worktree_path() == path)
                {
                    match result.outcome {
                        Ok(()) => {
                            let _ = diagnostic_line(format!(
                                "mutator_worktree_opened path={}\n",
                                path.display()
                            ));
                        }
                        Err(error) => {
                            let _ = diagnostic_line(format!(
                                "mutator_worktree_open_failed path={} reason={}\n",
                                path.display(),
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                            self.report_chat_failure(
                                index,
                                format!("Could not open worktree in File Explorer: {error:#}"),
                            );
                        }
                    }
                }
            }
            DirectoryOrigin::Backup {
                sequence, saved, ..
            } => {
                if self.backup.sequence == sequence {
                    if let BackupStatus::Saved {
                        path,
                        opening,
                        opening_error,
                        ..
                    } = &mut self.settings.backup
                    {
                        if *path == saved {
                            *opening = false;
                            *opening_error = result
                                .outcome
                                .err()
                                .map(|error| format!("Could not open File Explorer: {error:#}"));
                        }
                    }
                }
            }
        }
        self.frames.invalidate();
    }
}
