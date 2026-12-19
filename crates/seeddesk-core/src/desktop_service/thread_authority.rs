//! A connection-scoped broker proof, used by an authenticated service relay.
//! No application identity, permission label or feature payload crosses here.

use super::*;
use std::sync::{Arc, Mutex};

pub(super) const CALLER_THREAD_AUTHORITY: u8 = 1 << 3;
pub const MAX_PROOFS: usize = 16;
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    // An empty struct makes deny_unknown_fields apply to this tagged body.
    ValidateSender {},
    ResolveThread { process: u64, thread: u64 },
    ValidateThread { proof: u64 },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Ready {},
    Valid {},
    Thread {
        proof: u64,
        process: u32,
        thread: u32,
    },
    Denied {},
    Unavailable {},
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Denied,
    Unavailable,
}

struct Inner {
    connection: Mutex<ClientConnection>,
    cancelled: Arc<AtomicBool>,
    broken: AtomicBool,
}

/// One caller incarnation on one authenticated helper connection. A new D-Bus
/// sender gets a new authority even when it later has the same numeric PID.
#[derive(Clone)]
pub struct Authority(Arc<Inner>);

/// Not serializable or constructible from a numeric token. Its broker token
/// is meaningful only on the issuing connection, and the client checks that
/// association as well, before sending any validation request.
pub struct Thread {
    authority: Arc<Inner>,
    proof: u64,
    process: u32,
    thread: u32,
}

impl Thread {
    pub fn host_ids(&self) -> (u32, u32) {
        (self.process, self.thread)
    }
}

impl Authority {
    /// process must come from the private bus's authenticated sender, never portal method
    /// arguments.
    pub fn connect(
        path: &Path,
        process: crate::service_principal::DelegatedProcessIdentity,
        cancelled: Arc<AtomicBool>,
    ) -> std::result::Result<Self, Failure> {
        process.validate().map_err(|_| Failure::Denied)?;
        let connection =
            open_connection(path, TIMEOUT, Some(&cancelled)).map_err(|_| Failure::Unavailable)?;
        let mut packet =
            encoded_process_packet(&[], 0, process, false).map_err(|_| Failure::Unavailable)?;
        packet[13] |= CALLER_THREAD_AUTHORITY;
        send_encoded_packet(connection.as_raw_fd(), &packet, None)
            .map_err(|_| Failure::Unavailable)?;
        let authority = Self(Arc::new(Inner {
            connection: Mutex::new(connection),
            cancelled,
            broken: AtomicBool::new(false),
        }));
        let connection = authority
            .0
            .connection
            .lock()
            .map_err(|_| Failure::Unavailable)?;
        let reply = authority.receive(&connection)?;
        drop(connection);
        match reply {
            Reply::Ready {} => Ok(authority),
            Reply::Denied {} => Err(Failure::Denied),
            _ => Err(Failure::Unavailable),
        }
    }

    fn receive(&self, connection: &ClientConnection) -> std::result::Result<Reply, Failure> {
        let reply: Result<Reply> = (|| {
            wait_fd_watched(
                connection.as_raw_fd(),
                libc::POLLIN,
                SERVICE_CALL,
                TIMEOUT,
                Some(&self.0.cancelled),
            )?;
            let bytes = receive_answer(connection)?;
            if bytes.len() > 256 {
                bail!("thread proof answer exceeds its bound");
            }
            serde_json::from_slice(&bytes).map_err(Into::into)
        })();
        match reply {
            Ok(reply) => Ok(reply),
            Err(_) => {
                self.0.broken.store(true, Ordering::Release);
                shutdown_call(&connection.socket);
                Err(Failure::Denied)
            }
        }
    }

    fn request(&self, request: Request) -> std::result::Result<Reply, Failure> {
        if self.0.broken.load(Ordering::Acquire) || self.0.cancelled.load(Ordering::Acquire) {
            return Err(Failure::Denied);
        }
        let connection = self.0.connection.lock().map_err(|_| Failure::Unavailable)?;
        let body = serde_json::to_vec(&request).map_err(|_| Failure::Unavailable)?;
        if send_packet(connection.as_raw_fd(), &body, None, None, false).is_err() {
            self.0.broken.store(true, Ordering::Release);
            shutdown_call(&connection.socket);
            return Err(Failure::Denied);
        }
        match self.receive(&connection)? {
            Reply::Denied {} => Err(Failure::Denied),
            Reply::Unavailable {} => Err(Failure::Unavailable),
            reply => Ok(reply),
        }
    }

    pub fn validate_sender(&self) -> std::result::Result<(), Failure> {
        match self.request(Request::ValidateSender {})? {
            Reply::Valid {} => Ok(()),
            _ => Err(Failure::Denied),
        }
    }

    pub fn resolve_thread(
        &self,
        process: u64,
        thread: u64,
    ) -> std::result::Result<Thread, Failure> {
        match self.request(Request::ResolveThread { process, thread })? {
            Reply::Thread {
                proof,
                process,
                thread,
            } if proof != 0
                && process != 0
                && thread != 0
                && process <= i32::MAX as u32
                && thread <= i32::MAX as u32 =>
            {
                Ok(Thread {
                    authority: self.0.clone(),
                    proof,
                    process,
                    thread,
                })
            }
            _ => Err(Failure::Denied),
        }
    }

    pub fn validate_thread(&self, thread: &Thread) -> std::result::Result<(), Failure> {
        if !Arc::ptr_eq(&self.0, &thread.authority) {
            return Err(Failure::Denied);
        }
        match self.request(Request::ValidateThread {
            proof: thread.proof,
        })? {
            Reply::Valid {} => Ok(()),
            _ => Err(Failure::Denied),
        }
    }
}

/// One bounded typed command on an already authenticated lease. Descriptors
/// and origin headers are forbidden after the initial handshake.
pub fn receive_request(connection: &OwnedFd) -> Result<Request> {
    let body = answer_on(connection.as_raw_fd())?;
    if body.len() > 256 {
        bail!("thread proof request exceeds its bound");
    }
    serde_json::from_slice(&body).context("invalid thread proof operation")
}

pub fn send_reply(connection: &OwnedFd, reply: &Reply) -> Result<()> {
    answer_call(connection, &serde_json::to_vec(reply)?)
}

#[cfg(test)]
#[path = "thread_authority_tests.rs"]
mod tests;
