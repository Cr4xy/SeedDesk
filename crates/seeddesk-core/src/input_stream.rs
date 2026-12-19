//! Bounded input from a generation-authorized, authenticated service endpoint.
//! The endpoint is the capability. There is no filesystem device or listener.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub const KEYBOARD: u32 = 1;
pub const POINTER: u32 = 2;
pub const MAX_EVENTS: usize = 64;
pub const MAX_PACKET: usize = 128 * 1024;
pub const MAX_STREAMS: usize = 4;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Key {
        code: u32,
        pressed: bool,
    },
    KeySym {
        symbol: u32,
        pressed: bool,
    },
    Button {
        button: u32,
        pressed: bool,
    },
    Motion {
        dx: f64,
        dy: f64,
    },
    Absolute {
        x: f64,
        y: f64,
    },
    ScrollStop {
        horizontal: bool,
        vertical: bool,
    },
    Scroll {
        horizontal: f64,
        vertical: f64,
        discrete: bool,
        finish: bool,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub sequence: u64,
    pub events: Vec<Input>,
}

impl Frame {
    pub fn validate(&self, devices: u32) -> Result<()> {
        if self.sequence == 0 || self.events.is_empty() || self.events.len() > MAX_EVENTS {
            bail!("invalid input frame bounds");
        }
        for event in &self.events {
            let (needed, valid) = match event {
                Input::Key { code, .. } => (KEYBOARD, *code <= 767),
                Input::KeySym { symbol, .. } => (KEYBOARD, *symbol != 0),
                Input::Button { button, .. } => (POINTER, (272..=279).contains(button)),
                Input::Motion { dx, dy } => (POINTER, finite(*dx) && finite(*dy)),
                Input::Absolute { x, y } => (POINTER, finite(*x) && finite(*y)),
                Input::ScrollStop {
                    horizontal,
                    vertical,
                } => (POINTER, *horizontal || *vertical),
                Input::Scroll {
                    horizontal,
                    vertical,
                    ..
                } => (POINTER, finite(*horizontal) && finite(*vertical)),
            };
            if devices & needed == 0 || !valid {
                bail!("input exceeds granted devices or numeric bounds");
            }
        }
        Ok(())
    }
}

fn finite(value: f64) -> bool {
    value.is_finite() && value.abs() <= 1_000_000.0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub input: u64,
    pub devices: u32,
    pub keymap: String,
    pub modifiers: [u32; 4],
    pub regions: Vec<crate::model::Rect>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Modifiers {
    pub modifiers: [u32; 4],
}

pub fn pair() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    // Both halves have bounded kernel queues and cannot block the broker.
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
            fds.as_mut_ptr(),
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error()).context("create input endpoint");
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

pub fn send<T: Serialize>(fd: &OwnedFd, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_PACKET {
        bail!("input packet exceeds its bound");
    }
    let sent = unsafe {
        libc::send(
            fd.as_raw_fd(),
            bytes.as_ptr().cast(),
            bytes.len(),
            libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
        )
    };
    if sent != bytes.len() as isize {
        return Err(std::io::Error::last_os_error()).context("send input packet");
    }
    Ok(())
}

/// None means no packet yet; EOF, truncation and malformed packets are errors.
pub fn receive<T: serde::de::DeserializeOwned>(fd: &OwnedFd) -> Result<Option<T>> {
    // Peek the packet length first: idle grants allocate nothing per loop.
    let available = unsafe {
        libc::recv(
            fd.as_raw_fd(),
            std::ptr::null_mut(),
            0,
            libc::MSG_DONTWAIT | libc::MSG_PEEK | libc::MSG_TRUNC,
        )
    };
    if available < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(error).context("inspect input packet");
    }
    if available == 0 || available as usize > MAX_PACKET {
        bail!("input endpoint ended or packet exceeds bound");
    }
    let mut bytes = vec![0u8; available as usize];
    let count = unsafe {
        libc::recv(
            fd.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::MSG_DONTWAIT | libc::MSG_TRUNC,
        )
    };
    if count < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(error).context("receive input packet");
    }
    if count == 0 || count as usize > bytes.len() {
        bail!("input endpoint ended or packet truncated");
    }
    Ok(Some(serde_json::from_slice(&bytes[..count as usize])?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_and_device_bounds_are_enforced() {
        let frame = Frame {
            sequence: 1,
            events: vec![Input::Key {
                code: 30,
                pressed: true,
            }],
        };
        assert!(frame.validate(POINTER).is_err());
        frame.validate(KEYBOARD).unwrap();
        let (a, b) = pair().unwrap();
        assert!(receive::<Frame>(&b).unwrap().is_none());
        send(&a, &frame).unwrap();
        assert_eq!(receive::<Frame>(&b).unwrap().unwrap().events, frame.events);
        drop(a);
        assert!(receive::<Frame>(&b).is_err());
    }
}
