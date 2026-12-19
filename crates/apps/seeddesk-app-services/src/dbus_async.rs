//! Readiness-driven D-Bus after authentication. Partial frames and writes stay
//! owned here; waiting for a service or a person never blocks the dispatcher.
use super::{Connection, Error, Message, Result, MAX_MESSAGE_BYTES};
use std::{
    collections::VecDeque,
    io::{ErrorKind, Read, Write},
    os::fd::{AsFd, BorrowedFd},
};

const TURN_BYTES: usize = 64 * 1024;
const TURN_MESSAGES: usize = 32;
const QUEUE_MESSAGES: usize = 64;

/// A single-owner connection. Callers correlate replies by serial and dispatch
/// method calls themselves, replying now or retaining the call for later.
pub struct Channel {
    connection: Connection,
    incoming: Vec<u8>,
    received: VecDeque<Message>,
    outgoing: VecDeque<(u32, Vec<u8>)>,
    offset: usize,
    queued_bytes: usize,
}

impl Channel {
    /// Consume an authenticated connection with no outstanding synchronous call.
    pub fn new(mut connection: Connection) -> Result<Self> {
        connection.stream.set_nonblocking(true).map_err(io)?;
        connection.stream.set_read_timeout(None).map_err(io)?;
        connection.stream.set_write_timeout(None).map_err(io)?;
        let received = std::mem::take(&mut connection.stray);
        Ok(Self {
            connection,
            incoming: Vec::new(),
            received,
            outgoing: VecDeque::new(),
            offset: 0,
            queued_bytes: 0,
        })
    }

    pub fn unique_name(&self) -> &str {
        self.connection.unique_name()
    }

    pub fn send(&mut self, message: Message) -> Result<u32> {
        if self.outgoing.len() >= QUEUE_MESSAGES {
            return Err(Error::protocol("the message bus output queue is full"));
        }
        let serial = self.connection.next_serial;
        let bytes = message.encode(serial);
        if bytes.len() > MAX_MESSAGE_BYTES.saturating_sub(self.queued_bytes) {
            return Err(Error::protocol("the message bus output queue is too large"));
        }
        self.connection.next_serial = serial.wrapping_add(1).max(1);
        self.queued_bytes += bytes.len();
        self.outgoing.push_back((serial, bytes));
        Ok(serial)
    }

    /// Returns None if the front message was partially written; caller must close the stream rather
    /// than splice frames.
    pub fn discard_pending(&mut self) -> Option<Vec<u32>> {
        if self.offset != 0 {
            return None;
        }
        self.queued_bytes = 0;
        Some(self.outgoing.drain(..).map(|(serial, _)| serial).collect())
    }

    pub fn wants_write(&self) -> bool {
        !self.outgoing.is_empty()
    }

    /// True only when a bounded receive turn can deliver without more socket I/O.
    pub fn has_buffered_message(&self) -> bool {
        !self.received.is_empty()
            || match frame_size(&self.incoming) {
                Ok(Some(size)) => self.incoming.len() >= size,
                Ok(None) => false,
                Err(_) => true,
            }
    }

    /// Flush one fair turn. Register writable interest only while output remains.
    pub fn flush(&mut self) -> Result<()> {
        let mut budget = TURN_BYTES;
        while budget > 0 {
            let Some((_, bytes)) = self.outgoing.front() else {
                break;
            };
            let end = bytes.len().min(self.offset + budget);
            match self.connection.stream.write(&bytes[self.offset..end]) {
                Ok(0) => return Err(Error::transport("the message bus connection ended")),
                Ok(count) => {
                    self.offset += count;
                    self.queued_bytes -= count;
                    budget -= count;
                    if self.offset == bytes.len() {
                        self.outgoing.pop_front();
                        self.offset = 0;
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => break,
                Err(error) => return Err(io(error)),
            }
        }
        Ok(())
    }

    /// Read and decode one fair turn, retaining fragmented messages. No timeout,
    /// worker schedule or partial peer write changes a frame's meaning.
    pub fn receive(&mut self) -> Result<Vec<Message>> {
        let mut messages = Vec::new();
        let mut budget = TURN_BYTES;
        while messages.len() < TURN_MESSAGES {
            if let Some(message) = self.received.pop_front() {
                messages.push(message);
                continue;
            }
            if let Some(size) = frame_size(&self.incoming)? {
                if self.incoming.len() >= size {
                    messages.push(Message::decode(&self.incoming[..size])?);
                    self.incoming.drain(..size);
                    continue;
                }
            }
            if budget == 0 {
                break;
            }
            let mut bytes = [0_u8; 8192];
            let limit = bytes
                .len()
                .min(budget)
                .min(MAX_MESSAGE_BYTES - self.incoming.len());
            if limit == 0 {
                return Err(Error::protocol("the message bus input is too large"));
            }
            match self.connection.stream.read(&mut bytes[..limit]) {
                Ok(0) if messages.is_empty() => {
                    return Err(Error::transport("the message bus connection ended"))
                }
                Ok(0) => break,
                Ok(count) => {
                    budget -= count;
                    self.incoming.extend_from_slice(&bytes[..count]);
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                {
                    break
                }
                Err(error) => return Err(io(error)),
            }
        }
        Ok(messages)
    }
}

impl AsFd for Channel {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.connection.stream.as_fd()
    }
}

fn io(error: std::io::Error) -> Error {
    Error::transport(format!("the message bus connection ended: {error}"))
}

pub(super) fn frame_size(bytes: &[u8]) -> Result<Option<usize>> {
    if bytes.len() < 16 {
        return Ok(None);
    }
    let little = match bytes[0] {
        b'l' => true,
        b'B' => false,
        _ => return Err(Error::protocol("a D-Bus message had no byte order")),
    };
    if bytes[3] != 1 {
        return Err(Error::protocol(
            "a D-Bus message had an unknown protocol version",
        ));
    }
    let number = |at: usize| {
        let value = bytes[at..at + 4].try_into().expect("four header bytes");
        if little {
            u32::from_le_bytes(value) as usize
        } else {
            u32::from_be_bytes(value) as usize
        }
    };
    let total = number(12)
        .checked_add(7)
        .map(|size| size & !7)
        .and_then(|size| size.checked_add(16))
        .and_then(|size| size.checked_add(number(4)))
        .filter(|size| *size <= MAX_MESSAGE_BYTES)
        .ok_or_else(|| Error::protocol("a D-Bus message was larger than this app reads"))?;
    Ok(Some(total))
}

#[cfg(test)]
#[path = "dbus_async_tests.rs"]
mod tests;
