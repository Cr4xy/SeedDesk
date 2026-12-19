//! Cancellation shared by finite source and domain connection setup jobs.
//! The host owns their bounded worker queue, completion wake and joins.

use std::{
    os::unix::net::UnixStream,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{bail, Result};
use seeddesk_core::{
    dbus::Connection,
    socket_end::{self, EndOnDrop},
};

use super::discovery::Bus;

struct State {
    cancelled: seeddesk_wait::Flag,
    stream: Mutex<Option<UnixStream>>,
}

#[derive(Clone)]
pub struct SetupCancel(Arc<State>);

impl SetupCancel {
    pub fn new() -> Result<Self> {
        Ok(Self(Arc::new(State {
            cancelled: seeddesk_wait::Flag::new()?,
            stream: Mutex::new(None),
        })))
    }

    pub fn cancel(&self) {
        self.0.cancelled.raise();
        if let Some(stream) = self
            .0
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            socket_end::end_socket(stream);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.is_raised()
    }

    pub fn publish_stream(&self, stream: &UnixStream) -> Result<()> {
        self.publish_stream_before_lock(stream, || {})
    }

    pub fn publish_stream_before_lock(
        &self,
        stream: &UnixStream,
        before_lock: impl FnOnce(),
    ) -> Result<()> {
        let duplicate = stream.try_clone()?;
        before_lock();
        let mut published = self
            .0
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.is_cancelled() {
            socket_end::end_socket(&duplicate);
            bail!("the cooperation setup was cancelled before stream publication");
        }
        *published = Some(duplicate);
        drop(published);
        self.check()
    }

    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            bail!("the cooperation setup was cancelled");
        }
        Ok(())
    }

    /// Publish raw stream before blocking SASL/Hello so cancellation can close it immediately.
    pub fn open(&self, path: &Path, uid: u32) -> Result<Bus> {
        self.check()?;
        let stream = Connection::connect_stream_cancellable(path, Some(&self.0.cancelled))?;
        self.publish_stream(&stream)?;
        let connection = EndOnDrop::new(Connection::authenticate_stream(stream, uid)?);
        self.check()?;
        Ok(connection)
    }

    /// Keep the raw cancellation clone until the completed connection is
    /// accepted by its host owner; then steady state retains no extra FD.
    pub fn disarm(&self) {
        self.0
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }
}
