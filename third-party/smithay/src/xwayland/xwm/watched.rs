//! The window manager's connection to its X server, observed while it waits.
//!
//! Every request the window manager sends, every reply it waits for and
//! every flush goes through [`XwmConnection`], which tells an
//! [`XwmServerWaits`] the compositor supplied when such a call begins and
//! when it returns. Each of those calls can wait for the X server: a reply
//! for as long as the server takes to send it, a request or a flush for as
//! long as the server leaves its socket full. Without this a compositor
//! cannot tell that the thread calling the window manager is stuck on a
//! server that stopped answering, nor which one.
//!
//! Only the calls are observed, never the event thread's wait for the next
//! event: [`X11Source`](crate::utils::x11rb::X11Source) reads events on its
//! own thread from the inner connection, and that wait lasts for as long as
//! the server has nothing to say.

use std::{fmt, io::IoSlice, sync::Arc};

use x11rb::{
    connection::{
        BufWithFds, Connection, DiscardMode, RawEventAndSeqNumber, ReplyOrError, RequestConnection,
        RequestKind, SequenceNumber,
    },
    cookie::{Cookie, CookieWithFds, VoidCookie},
    errors::{ConnectionError, ParseError, ReplyOrIdError},
    protocol::{xproto::Setup, Event},
    rust_connection::RustConnection,
    utils::RawFdContainer,
    x11_utils::{ExtensionInformation, TryParse, TryParseFd, X11Error},
};

/// Told when the window manager begins and ends a call that can wait for its
/// X server. Calls never nest; [`end`](Self::end) follows every
/// [`begin`](Self::begin), whatever the call returned.
pub trait XwmServerWaits: Send + Sync + fmt::Debug {
    /// A call that can wait for the X server begins.
    fn begin(&self);
    /// That call returned.
    fn end(&self);

    /// Maximum number of unhandled events the window manager holds for this X
    /// server before ending it.
    fn held_event_limit(&self) -> usize {
        crate::utils::x11rb::MAX_HELD_X_EVENTS
    }

    /// The X server sent more than `limit` events the window manager had not
    /// handled yet. Called once, from the window manager's event thread, after
    /// the held events were dropped and before the connection is shut down and
    /// reported closed, so that the reason can be recorded first.
    fn overflowed(&self, _limit: usize) {}
}

/// One observed call, from its beginning to its end.
pub(crate) struct Waiting<'a>(&'a dyn XwmServerWaits);

impl<'a> Waiting<'a> {
    pub(crate) fn begin(waits: &'a dyn XwmServerWaits) -> Self {
        waits.begin();
        Self(waits)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// The window manager's connection: a [`RustConnection`] whose every call
/// that can wait for the server is observed.
#[derive(Debug)]
pub(crate) struct XwmConnection {
    inner: Arc<RustConnection>,
    waits: Option<Arc<dyn XwmServerWaits>>,
}

impl XwmConnection {
    pub(crate) fn new(inner: RustConnection, waits: Option<Arc<dyn XwmServerWaits>>) -> Self {
        Self {
            inner: Arc::new(inner),
            waits,
        }
    }

    /// The connection itself, for the event thread, whose wait is not observed.
    pub(crate) fn inner(&self) -> &Arc<RustConnection> {
        &self.inner
    }

    fn waiting<T>(&self, call: impl FnOnce(&RustConnection) -> T) -> T {
        let _waiting = self.waits.as_deref().map(Waiting::begin);
        call(&self.inner)
    }
}

/// The sequence number of a cookie of the inner connection, which is taken
/// over by a cookie of this one: the inner cookie must not discard its reply.
fn sequence<C>(cookie: C, number: impl FnOnce(&C) -> SequenceNumber) -> SequenceNumber {
    let sequence = number(&cookie);
    std::mem::forget(cookie);
    sequence
}

impl RequestConnection for XwmConnection {
    type Buf = <RustConnection as RequestConnection>::Buf;

    fn send_request_with_reply<R>(
        &self,
        bufs: &[IoSlice<'_>],
        fds: Vec<RawFdContainer>,
    ) -> Result<Cookie<'_, Self, R>, ConnectionError>
    where
        R: TryParse,
    {
        let sequence = self.waiting(|inner| {
            inner
                .send_request_with_reply::<R>(bufs, fds)
                .map(|cookie| sequence(cookie, Cookie::sequence_number))
        })?;
        Ok(Cookie::new(self, sequence))
    }

    fn send_request_with_reply_with_fds<R>(
        &self,
        bufs: &[IoSlice<'_>],
        fds: Vec<RawFdContainer>,
    ) -> Result<CookieWithFds<'_, Self, R>, ConnectionError>
    where
        R: TryParseFd,
    {
        let sequence = self.waiting(|inner| {
            inner
                .send_request_with_reply_with_fds::<R>(bufs, fds)
                .map(|cookie| sequence(cookie, CookieWithFds::sequence_number))
        })?;
        Ok(CookieWithFds::new(self, sequence))
    }

    fn send_request_without_reply(
        &self,
        bufs: &[IoSlice<'_>],
        fds: Vec<RawFdContainer>,
    ) -> Result<VoidCookie<'_, Self>, ConnectionError> {
        let sequence = self.waiting(|inner| {
            inner
                .send_request_without_reply(bufs, fds)
                .map(|cookie| sequence(cookie, VoidCookie::sequence_number))
        })?;
        Ok(VoidCookie::new(self, sequence))
    }

    fn discard_reply(&self, sequence: SequenceNumber, kind: RequestKind, mode: DiscardMode) {
        self.inner.discard_reply(sequence, kind, mode);
    }

    fn prefetch_extension_information(&self, extension_name: &'static str) -> Result<(), ConnectionError> {
        self.waiting(|inner| inner.prefetch_extension_information(extension_name))
    }

    fn extension_information(
        &self,
        extension_name: &'static str,
    ) -> Result<Option<ExtensionInformation>, ConnectionError> {
        self.waiting(|inner| inner.extension_information(extension_name))
    }

    fn wait_for_reply_or_raw_error(
        &self,
        sequence: SequenceNumber,
    ) -> Result<ReplyOrError<Self::Buf>, ConnectionError> {
        self.waiting(|inner| inner.wait_for_reply_or_raw_error(sequence))
    }

    fn wait_for_reply(&self, sequence: SequenceNumber) -> Result<Option<Self::Buf>, ConnectionError> {
        self.waiting(|inner| inner.wait_for_reply(sequence))
    }

    fn wait_for_reply_with_fds_raw(
        &self,
        sequence: SequenceNumber,
    ) -> Result<ReplyOrError<BufWithFds<Self::Buf>, Self::Buf>, ConnectionError> {
        self.waiting(|inner| inner.wait_for_reply_with_fds_raw(sequence))
    }

    fn check_for_raw_error(&self, sequence: SequenceNumber) -> Result<Option<Self::Buf>, ConnectionError> {
        self.waiting(|inner| inner.check_for_raw_error(sequence))
    }

    fn prefetch_maximum_request_bytes(&self) {
        self.waiting(|inner| inner.prefetch_maximum_request_bytes());
    }

    fn maximum_request_bytes(&self) -> usize {
        self.waiting(|inner| inner.maximum_request_bytes())
    }

    fn parse_error(&self, error: &[u8]) -> Result<X11Error, ParseError> {
        self.inner.parse_error(error)
    }

    fn parse_event(&self, event: &[u8]) -> Result<Event, ParseError> {
        self.inner.parse_event(event)
    }
}

impl Connection for XwmConnection {
    fn wait_for_raw_event_with_sequence(&self) -> Result<RawEventAndSeqNumber<Self::Buf>, ConnectionError> {
        self.waiting(|inner| inner.wait_for_raw_event_with_sequence())
    }

    fn poll_for_raw_event_with_sequence(
        &self,
    ) -> Result<Option<RawEventAndSeqNumber<Self::Buf>>, ConnectionError> {
        self.inner.poll_for_raw_event_with_sequence()
    }

    fn flush(&self) -> Result<(), ConnectionError> {
        self.waiting(|inner| inner.flush())
    }

    fn setup(&self) -> &Setup {
        self.inner.setup()
    }

    fn generate_id(&self) -> Result<u32, ReplyOrIdError> {
        self.waiting(|inner| inner.generate_id())
    }
}
