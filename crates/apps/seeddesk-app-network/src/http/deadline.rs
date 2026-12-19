//! The whole-request deadline, kept by SeedDesk itself on every read and
//! write.
//!
//! A request's patience is a deadline: [`super::Request::send`] sets it when
//! the request starts, and every read and write of that request — its
//! connection, TLS handshake, request, head and body — waits at most until
//! that moment and then fails as ureq's own timeout does, which
//! [`super::Failure`] calls [`super::Failure::TimedOut`].
//!
//! # Why SeedDesk keeps it rather than ureq
//!
//! ureq checks its whole-request timeout (`timeout_global`) between the steps
//! of a request, and hands each read and write only the time left, as a
//! duration (`NextTimeout`) the socket then waits for afresh. So a server
//! that sends a byte now and then can stretch a request far past that
//! timeout:
//!
//! - Below TLS, ureq's `RustlsTransport` hands every socket read that one TLS
//!   read takes — every piece of a record, and the whole handshake — the one
//!   duration measured when that TLS read began
//!   (`TransportAdapter::set_timeout`), so a byte within each such duration
//!   keeps the request reading: a whole 16 KiB record per TLS read, and a
//!   handshake for as long as the server likes. A CONNECT proxy's answer is
//!   read the same way.
//! - Once the deadline has passed, `NextTimeout::not_zero` (ureq 3.5.0,
//!   `timings.rs`) turns the zero left into a fresh
//!   one-second socket timeout for each read and write it is handed to.
//!   Since 3.4.1, ureq refuses a zero budget for the reads and writes it asks
//!   of a connection itself (`pool.rs`), which ends a plain HTTP request on
//!   time, but not where the zero reaches a transport another way, as
//!   connecting does.
//!
//! Reporting this to the ureq project would make sense in future. If ureq
//! comes to keep the deadline across every read and write itself, this layer
//! can be removed and the agent built with `Config::new_agent` again.
//!
//! # How a request's deadline reaches its connection
//!
//! A connection may outlive the request that opened it: ureq keeps it for the
//! next request to the same host, and hands it nothing of that request but
//! the durations above. ureq reads and writes a request's connection only on
//! the thread that asks it — [`super::Request::send`] for everything up to the
//! answer's head, and [`super::Response::bytes`] for its body — so each of
//! them puts the request's deadline in force on its own thread for as long
//! as it runs ([`Within`]), and every read and write on that thread keeps to
//! it, whichever request opened the connection. The answer carries the
//! deadline from one to the other, so its body keeps to the deadline its
//! request started with on whichever thread reads it.
//!
//! What lies inside one step of ureq's is not this layer's to cut: a write is
//! one call into the transport, which the kernel may take in a few pieces,
//! each waiting at most until the deadline, when a server reads a request
//! larger than the socket's send buffer slowly. Every request an app sends
//! fits that buffer, which takes it at once. Resolving a name is ureq's own
//! wait on its whole-request timeout, which [`super::Client`] keeps setting.
//!
//! # Its ureq interface may change
//!
//! The connector and transport traits this layer implements are ureq's
//! `unversioned` interface, which may change in any minor release. SeedDesk
//! pins ureq exactly (`ureq = "=3.5.0"` in this crate's `Cargo.toml`), so such
//! a change can only arrive with an upgrade, and then fails that upgrade's
//! gate here, for whoever upgrades to adapt it.

use std::cell::Cell;
use std::time::{Duration, Instant};

use ureq::config::Config;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::time::Duration as Left;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, NextTimeout, RustlsConnector,
    TcpConnector, Transport,
};
use ureq::{Agent, Error, Timeout};

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// One request's deadline, in force on this thread for as long as this is
/// held; the deadline in force before it is again once it is dropped. `None`
/// is a request with no deadline, which ureq's own timeouts bound.
pub(super) struct Within(Option<Instant>);

impl Within {
    pub(super) fn enter(deadline: Option<Instant>) -> Self {
        Self(DEADLINE.replace(deadline))
    }
}

impl Drop for Within {
    fn drop(&mut self) {
        DEADLINE.set(self.0);
    }
}

/// Builds a ureq `Agent` mirroring `DefaultConnector` (CONNECT proxy -> TCP -> rustls TLS) with
/// `Deadline` between socket and TLS
/// so every TLS read and write honors the thread-local deadline.
pub(super) fn agent(config: Config) -> Agent {
    Agent::with_parts(config, connector(), DefaultResolver::default())
}

pub(super) fn connector() -> impl Connector {
    Deadline(
        ().chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default()),
    )
    .chain(RustlsConnector::default())
}

/// A connector that opens nothing once its request's deadline has passed,
/// and keeps every connection it opens to the deadline of whichever request
/// uses it.
#[derive(Debug)]
struct Deadline<C>(C);

impl<In: Transport, C: Connector<In>> Connector<In> for Deadline<C> {
    type Out = Bounded<C::Out>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, Error> {
        within(details.timeout)?;
        Ok(self.0.connect(details, chained)?.map(Bounded))
    }
}

/// A connection whose every read and write waits at most until the deadline
/// in force on the thread making it.
#[derive(Debug)]
struct Bounded<T>(T);

impl<T: Transport> Transport for Bounded<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.0.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let timeout = within(timeout)?;
        self.0.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let timeout = within(timeout)?;
        self.0.await_input(timeout)
    }

    fn is_open(&mut self) -> bool {
        self.0.is_open()
    }

    fn is_tls(&self) -> bool {
        self.0.is_tls()
    }
}

/// Clamps ureq's `NextTimeout` to the remaining thread-local `DEADLINE`, keeping ureq's budget if
/// shorter and returning an immediate timeout if either has elapsed.
fn within(given: NextTimeout) -> Result<NextTimeout, Error> {
    let Some(deadline) = DEADLINE.get() else {
        return Ok(given);
    };
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(Error::Timeout(Timeout::Global));
    }
    match given.after {
        Left::Exact(after) if after.is_zero() => Err(Error::Timeout(given.reason)),
        Left::Exact(after) if after < left => Ok(given),
        _ => Ok(NextTimeout {
            after: Left::Exact(whole_microseconds(left)),
            reason: Timeout::Global,
            per_read: given.per_read,
            per_write: given.per_write,
        }),
    }
}

/// `left` rounded up to whole microseconds, the finest a socket timeout
/// takes, so that a socket's wait never ends before the deadline.
fn whole_microseconds(left: Duration) -> Duration {
    let micros = left.as_nanos().div_ceil(1000);
    Duration::from_micros(u64::try_from(micros).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use ureq::unversioned::transport::time::Duration as Left;
    use ureq::unversioned::transport::NextTimeout;
    use ureq::{Error, Timeout};

    use super::{whole_microseconds, within, Within};

    fn handed(after: Left) -> NextTimeout {
        NextTimeout {
            after,
            reason: Timeout::RecvBody,
            per_read: None,
            per_write: None,
        }
    }

    #[test]
    fn with_no_deadline_in_force_what_ureq_hands_is_kept() {
        let given = handed(Left::Exact(Duration::from_secs(3)));
        assert_eq!(within(given).ok(), Some(given));
        assert_eq!(
            within(handed(Left::NotHappening)).ok(),
            Some(handed(Left::NotHappening))
        );
    }

    #[test]
    fn a_wait_lasts_until_the_deadline_and_no_longer() {
        let before = Instant::now();
        let deadline = before + Duration::from_secs(3600);
        let _within = Within::enter(Some(deadline));
        for given in [
            handed(Left::NotHappening),
            handed(Left::Exact(Duration::from_secs(7200))),
        ] {
            let bounded = within(given).expect("time left");
            assert_eq!(bounded.reason, Timeout::Global);
            let Left::Exact(after) = bounded.after else {
                panic!("a wait with no end: {bounded:?}");
            };
            assert!(after > Duration::ZERO);
            assert!(after <= whole_microseconds(deadline - before), "{after:?}");
        }
        let shorter = handed(Left::Exact(Duration::from_secs(1)));
        assert_eq!(within(shorter).ok(), Some(shorter));
    }

    #[test]
    fn past_the_deadline_or_ureqs_own_budget_nothing_waits() {
        {
            let _within = Within::enter(Some(Instant::now()));
            assert!(matches!(
                within(handed(Left::Exact(Duration::from_secs(1)))),
                Err(Error::Timeout(Timeout::Global))
            ));
            assert!(matches!(
                within(handed(Left::NotHappening)),
                Err(Error::Timeout(Timeout::Global))
            ));
        }
        let _within = Within::enter(Some(Instant::now() + Duration::from_secs(3600)));
        assert!(matches!(
            within(handed(Left::Exact(Duration::ZERO))),
            Err(Error::Timeout(Timeout::RecvBody))
        ));
    }

    #[test]
    fn a_deadline_is_in_force_only_on_its_thread_while_it_is_held() {
        let outer = Instant::now() + Duration::from_secs(3600);
        let given = handed(Left::Exact(Duration::from_secs(1)));
        {
            let _outer = Within::enter(Some(outer));
            {
                let _inner = Within::enter(Some(Instant::now()));
                assert!(within(given).is_err(), "the inner deadline passed");
            }
            assert_eq!(within(given).ok(), Some(given), "the outer one again");
        }
        let elsewhere = std::thread::spawn(move || {
            let _held = Within::enter(Some(Instant::now()));
            within(given).is_err()
        });
        assert!(elsewhere.join().expect("the other thread"));
        assert_eq!(
            within(given).ok(),
            Some(given),
            "another thread's deadline is not this one's"
        );
    }

    #[test]
    fn a_socket_wait_is_never_cut_below_the_deadline() {
        assert_eq!(
            whole_microseconds(Duration::from_nanos(1)),
            Duration::from_micros(1)
        );
        assert_eq!(
            whole_microseconds(Duration::from_nanos(2_000)),
            Duration::from_micros(2)
        );
        assert_eq!(
            whole_microseconds(Duration::from_nanos(2_001)),
            Duration::from_micros(3)
        );
    }
}
