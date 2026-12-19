//! A standing request whose UI owner can end its actual registration.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{
    decoded_answer, recv, send_request, service_address, set_socket_timeout, Errno, HangUp,
    NoAnswer, RecvFlags, Subscription, Timeout, MAX_SERVICE_BODY_BYTES, SERVICE_HEADER_BYTES,
};

const CANCELLATION_CHECK: Duration = Duration::from_millis(250);

#[derive(Default)]
struct State {
    cancelled: bool,
    socket: Option<HangUp>,
}

/// The UI's ownership of one subscription. Dropping it cancels the request.
/// Cancellation shuts down the socket itself, including fork-inherited copies;
/// it neither joins a worker nor waits for the desktop to acknowledge it.
pub struct SubscriptionCancel(Arc<Mutex<State>>);

/// The worker's single-use right to open the corresponding subscription.
pub struct SubscriptionToken(Arc<Mutex<State>>);

/// Create cancellation ownership before starting the worker. Cancellation
/// before admission sends nothing; cancellation during the bounded connect/send
/// ends the connection before it can wait for confirmation.
pub fn subscription_pair() -> (SubscriptionCancel, SubscriptionToken) {
    let state = Arc::new(Mutex::new(State::default()));
    (
        SubscriptionCancel(Arc::clone(&state)),
        SubscriptionToken(state),
    )
}

impl SubscriptionCancel {
    pub fn is_cancelled(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancelled
    }

    pub fn cancel(&self) {
        let socket = {
            let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
            state.cancelled = true;
            state.socket.take()
        };
        if let Some(socket) = socket {
            socket.hang_up();
        }
    }
}

impl Drop for SubscriptionCancel {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A subscription cannot establish a mutation outcome on any transport failure.
/// Services still distinguish a malformed message from a lost terminal answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubscriptionError {
    Cancelled,
    Request(NoAnswer),
    Disconnected,
    InvalidMessage,
}

/// One exact request and its subsequent bounded packets. Human confirmation
/// has no total deadline: only setup retains the ordinary four-second cap.
/// The receive readiness bound checks cancellation, never guesses an outcome.
pub struct CancelableSubscription {
    subscription: Subscription,
    token: SubscriptionToken,
}

impl SubscriptionToken {
    fn cancelled(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancelled
    }

    /// Send exactly once on the existing credential-bearing relay. No
    /// descriptors or delegated origins are added to the packet.
    pub fn subscribe(self, body: &[u8]) -> Result<CancelableSubscription, SubscriptionError> {
        self.subscribe_at(
            &service_address().map_err(SubscriptionError::Request)?,
            body,
        )
    }

    /// Supply already opened files in the order named by a desktop
    /// function call. The portal replaces each with a read-only view.
    pub fn subscribe_with_files(
        self,
        body: &[u8],
        files: &[std::fs::File],
    ) -> Result<CancelableSubscription, SubscriptionError> {
        if files.is_empty() {
            return self.subscribe(body);
        }
        if self.cancelled() {
            return Err(SubscriptionError::Cancelled);
        }
        if !super::sandboxed() || files.len() > 16 {
            return Err(SubscriptionError::Disconnected);
        }
        let socket = super::send_with_files(
            &service_address().map_err(SubscriptionError::Request)?,
            body,
            None,
            &mut Instant::now,
            files,
        )
        .map_err(SubscriptionError::Request)?;
        self.attach(Subscription {
            socket,
            packet: vec![0; SERVICE_HEADER_BYTES + MAX_SERVICE_BODY_BYTES],
        })
    }

    fn subscribe_at(
        self,
        address: &super::SocketAddrUnix,
        body: &[u8],
    ) -> Result<CancelableSubscription, SubscriptionError> {
        if self.cancelled() {
            return Err(SubscriptionError::Cancelled);
        }
        let socket = send_request(address, body, None, &mut Instant::now)
            .map_err(SubscriptionError::Request)?;
        self.attach(Subscription {
            socket,
            packet: vec![0; SERVICE_HEADER_BYTES + MAX_SERVICE_BODY_BYTES],
        })
    }

    fn attach(
        self,
        subscription: Subscription,
    ) -> Result<CancelableSubscription, SubscriptionError> {
        set_socket_timeout(
            &subscription.socket,
            Timeout::Recv,
            Some(CANCELLATION_CHECK),
        )
        .map_err(|_| SubscriptionError::Disconnected)?;
        let handle = subscription
            .hang_up_handle()
            .map_err(|_| SubscriptionError::Disconnected)?;
        // Check cancellation under the same lock as handle installation so a concurrent cancel
        // cannot miss the new socket.
        {
            let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if state.cancelled {
                handle.hang_up();
                return Err(SubscriptionError::Cancelled);
            }
            state.socket = Some(handle);
        }
        Ok(CancelableSubscription {
            subscription,
            token: self,
        })
    }
}

impl CancelableSubscription {
    /// Wait for one whole packet, until cancellation or loss of the connection.
    /// An idle protected prompt may stay open however long its owner needs.
    pub fn next_message(&mut self) -> Result<&[u8], SubscriptionError> {
        self.next_message_using(|socket, packet| recv(socket, packet, RecvFlags::TRUNC))
    }

    fn next_message_using(
        &mut self,
        mut receive: impl FnMut(&super::Call, &mut [u8]) -> Result<(usize, usize), Errno>,
    ) -> Result<&[u8], SubscriptionError> {
        loop {
            if self.token.cancelled() {
                return Err(SubscriptionError::Cancelled);
            }
            let read = receive(
                &self.subscription.socket,
                self.subscription.packet.as_mut_slice(),
            );
            if self.token.cancelled() {
                return Err(SubscriptionError::Cancelled);
            }
            match read {
                Err(Errno::AGAIN | Errno::INTR) => continue,
                Err(_) | Ok((0, _)) => return Err(SubscriptionError::Disconnected),
                Ok((read, complete)) => {
                    if complete > self.subscription.packet.len() {
                        return Err(SubscriptionError::InvalidMessage);
                    }
                    return decoded_answer(&self.subscription.packet[..read])
                        .map_err(|_| SubscriptionError::InvalidMessage);
                }
            }
        }
    }
}

impl Drop for CancelableSubscription {
    fn drop(&mut self) {
        let socket = self
            .token
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .socket
            .take();
        if let Some(socket) = socket {
            socket.hang_up();
        }
        // Subscription's existing Call guard also ends the underlying socket.
    }
}

#[cfg(test)]
mod tests;
