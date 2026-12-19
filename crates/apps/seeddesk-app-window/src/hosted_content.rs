//! Cross-process content lending (`seeddesk-hosted-content-v1`): a [`Loan`] lends this launch's
//! content to another window via [`crate::shell::Desk::show_hosted_content`]. While that window
//! holds keyboard focus, the desktop treats this launch's programs as active and grants them
//! clipboard access.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};

use seeddesk_app_ui::hosted_content_protocol::{
    seeddesk_hosted_content_manager_v1::{self, SeeddeskHostedContentManagerV1},
    seeddesk_hosted_content_v1::{self, SeeddeskHostedContentV1},
};
use smithay_client_toolkit::reexports::client::backend::WaylandError;
use smithay_client_toolkit::reexports::client::globals::{registry_queue_init, GlobalListContents};
use smithay_client_toolkit::reexports::client::protocol::wl_registry::{self, WlRegistry};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, EventQueue, QueueHandle};

/// Uses its own Wayland connection so the loan can outlive the process's last window while still
/// ending on process exit.
pub struct Loan {
    token: String,
    link: Link,
}

enum Link {
    Compositor {
        connection: Connection,
        queue: EventQueue<Answer>,
    },
    #[cfg(any(test, feature = "test-support"))]
    Test(std::os::unix::net::UnixStream),
}

impl Loan {
    /// Blocks for the compositor's reply; do not call on a window thread.
    #[must_use]
    pub fn lend() -> Option<Self> {
        let connection = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<Answer>(&connection).ok()?;
        let handle = queue.handle();
        let manager: SeeddeskHostedContentManagerV1 = globals.bind(&handle, 1..=1, ()).ok()?;
        manager.lend(&handle, ());
        let mut answer = Answer::default();
        queue.roundtrip(&mut answer).ok()?;
        Some(Self {
            token: answer.token?,
            link: Link::Compositor { connection, queue },
        })
    }

    /// Creates a test loan without a compositor; the returned socket peer reads EOF once the loan
    /// drops. Panics if a socket pair cannot be created.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn for_test(token: &str) -> (Self, std::os::unix::net::UnixStream) {
        let (link, end) = std::os::unix::net::UnixStream::pair().expect("a pair of sockets");
        link.set_nonblocking(true).expect("a nonblocking socket");
        let loan = Self {
            token: token.to_owned(),
            link: Link::Test(link),
        };
        (loan, end)
    }

    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Reads pending compositor events; call whenever the loan's file descriptor is readable.
    /// Errors when the compositor disconnects and ends the loan.
    pub fn attend(&mut self) -> io::Result<()> {
        match &mut self.link {
            Link::Compositor { connection, queue } => {
                if let Some(reading) = connection.prepare_read() {
                    match reading.read() {
                        Ok(_) => {}
                        Err(WaylandError::Io(error))
                            if error.kind() == io::ErrorKind::WouldBlock => {}
                        Err(error) => return Err(io::Error::other(error)),
                    }
                }
                queue
                    .dispatch_pending(&mut Answer::default())
                    .map(drop)
                    .map_err(io::Error::other)
            }
            #[cfg(any(test, feature = "test-support"))]
            Link::Test(link) => match io::Read::read(link, &mut [0; 8]) {
                Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(_) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
                Err(error) => Err(error),
            },
        }
    }
}

impl AsFd for Loan {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match &self.link {
            Link::Compositor { connection, .. } => connection.as_fd(),
            #[cfg(any(test, feature = "test-support"))]
            Link::Test(link) => link.as_fd(),
        }
    }
}

#[derive(Default)]
struct Answer {
    token: Option<String>,
}

impl Dispatch<WlRegistry, GlobalListContents> for Answer {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<SeeddeskHostedContentManagerV1, ()> for Answer {
    fn event(
        _: &mut Self,
        _: &SeeddeskHostedContentManagerV1,
        _: seeddesk_hosted_content_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<SeeddeskHostedContentV1, ()> for Answer {
    fn event(
        state: &mut Self,
        _: &SeeddeskHostedContentV1,
        event: seeddesk_hosted_content_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let seeddesk_hosted_content_v1::Event::Token { token } = event {
            state.token = Some(token);
        }
    }
}
