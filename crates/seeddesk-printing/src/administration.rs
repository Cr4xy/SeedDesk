//! Administration of one explicitly selected local scheduler, through the
//! fixed helper and the scheduler's ordinary CUPS operations.
use crate::{ipp::Group, Attribute, Client, Error, IppResponse, Printer};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::Path,
    process::Command,
    time::Duration,
};

const HELPER: &str = "/usr/lib/seeddesk/printing-admin-v1";
/// The helper's request format. A helper of another format refuses the
/// request as unsupported rather than reading its arguments differently.
const REQUEST_VERSION: &str = "2";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResponseCredentials {
    pid: libc::pid_t,
    uid: libc::uid_t,
    gid: libc::gid_t,
}

/// Credentials belong to the writer of the response, rather than to the
/// process that called listen(). The latter can be systemd for cups.socket.
pub(crate) struct ResponseStream {
    stream: UnixStream,
    sender: Option<ResponseCredentials>,
}

impl ResponseStream {
    pub(crate) fn new(stream: UnixStream) -> io::Result<Self> {
        let enabled: libc::c_int = 1;
        // SAFETY: the option points to a live integer of the declared size.
        if unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&enabled as *const libc::c_int).cast(),
                std::mem::size_of_val(&enabled) as _,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            stream,
            sender: None,
        })
    }

    pub(crate) fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(timeout)
    }

    pub(crate) fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.set_write_timeout(timeout)
    }

    pub(crate) fn scheduler(&self, path: &Path) -> Result<SchedulerIdentity, Error> {
        SchedulerIdentity::responded(self.sender.ok_or(Error::Unavailable)?, path)
    }
}

impl Read for ResponseStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        // usize storage provides cmsghdr alignment; surplus room lets us close
        // unexpected SCM_RIGHTS descriptors before refusing the response.
        let mut control = [0usize; 32];
        let mut iovec = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        // SAFETY: a zeroed msghdr is valid before setting its buffer fields.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut iovec;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of_val(&control);
        // SAFETY: all buffers are writable for their lengths and remain live.
        let count = unsafe {
            libc::recvmsg(
                self.stream.as_raw_fd(),
                &mut message,
                libc::MSG_CMSG_CLOEXEC,
            )
        };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut sender = None;
        let mut valid = message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) == 0;
        // SAFETY: the kernel returned bounded, aligned ancillary storage.
        let mut header = unsafe { libc::CMSG_FIRSTHDR(&message) };
        while !header.is_null() {
            // SAFETY: CMSG_FIRSTHDR/NXTHDR identify headers in control.
            let current = unsafe { &*header };
            if current.cmsg_level == libc::SOL_SOCKET && current.cmsg_type == libc::SCM_CREDENTIALS
            {
                // SAFETY: CMSG_LEN is pure size arithmetic.
                if current.cmsg_len
                    != unsafe { libc::CMSG_LEN(std::mem::size_of::<libc::ucred>() as _) } as usize
                    || sender.is_some()
                {
                    valid = false;
                } else {
                    // SAFETY: the exact ucred payload length was checked.
                    let credentials = unsafe {
                        std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<libc::ucred>())
                    };
                    sender = Some(ResponseCredentials {
                        pid: credentials.pid,
                        uid: credentials.uid,
                        gid: credentials.gid,
                    });
                }
            } else {
                valid = false;
                if current.cmsg_level == libc::SOL_SOCKET && current.cmsg_type == libc::SCM_RIGHTS {
                    // SAFETY: CMSG_LEN is pure size arithmetic.
                    let base = unsafe { libc::CMSG_LEN(0) } as usize;
                    for index in 0..current.cmsg_len.saturating_sub(base)
                        / std::mem::size_of::<libc::c_int>()
                    {
                        // SAFETY: the kernel supplied these complete descriptors.
                        let descriptor = unsafe {
                            std::ptr::read_unaligned(
                                libc::CMSG_DATA(header).cast::<libc::c_int>().add(index),
                            )
                        };
                        // SAFETY: every delivered SCM_RIGHTS descriptor is ours.
                        unsafe { libc::close(descriptor) };
                    }
                }
            }
            // SAFETY: message and its aligned control storage remain live.
            header = unsafe { libc::CMSG_NXTHDR(&message, header) };
        }
        if count == 0 && sender.is_none() && valid {
            return Ok(0);
        }
        if !valid
            || sender.is_none_or(|value| value.pid <= 1)
            || self.sender.is_some_and(|previous| Some(previous) != sender)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "printing response sender changed or was not identified",
            ));
        }
        self.sender = sender;
        Ok(count as usize)
    }
}

impl Write for ResponseStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SchedulerIdentity {
    pub boot: String,
    pub pid: u32,
    pub start: u64,
    pub socket_device: u64,
    pub socket_inode: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct QueueIdentity {
    pub scheduler: SchedulerIdentity,
    /// The scheduler's `printer-id`. CUPS gives every new queue the next
    /// number and never hands one out twice while the same process runs, so
    /// with `scheduler` it names one queue rather than whatever has its name.
    pub printer_id: u32,
}

impl SchedulerIdentity {
    fn responded(credentials: ResponseCredentials, path: &Path) -> Result<Self, Error> {
        if credentials.pid <= 1 || credentials.uid != 0 {
            return Err(Error::Unavailable);
        }
        let stat = fs::read_to_string(format!("/proc/{}/stat", credentials.pid))?;
        let start = stat
            .rsplit_once(')')
            .and_then(|(_, fields)| fields.split_whitespace().nth(19))
            .and_then(|value| value.parse().ok())
            .ok_or(Error::Unavailable)?;
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?
            .trim()
            .to_owned();
        let metadata = fs::metadata(path)?;
        if !valid_uuid(&boot) {
            return Err(Error::Unavailable);
        }
        Ok(Self {
            boot,
            pid: credentials.pid as u32,
            start,
            socket_device: metadata.dev(),
            socket_inode: metadata.ino(),
        })
    }

    fn argument(&self) -> Result<String, AdministrationError> {
        if !valid_uuid(&self.boot) || self.pid <= 1 || self.start == 0 || self.socket_inode == 0 {
            return Err(failure(AdministrationFailure::Invalid));
        }
        Ok(format!(
            "{}:{}:{}:{}:{}",
            self.boot, self.pid, self.start, self.socket_device, self.socket_inode
        ))
    }
}

fn valid_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

fn valid_printer_id(value: u32) -> bool {
    (1..=i32::MAX as u32).contains(&value)
}

pub(crate) fn queue_identity(response: &IppResponse, group: &Group) -> Option<QueueIdentity> {
    let Some(Attribute::Integer(values)) = group.get("printer-id") else {
        return None;
    };
    let [printer_id] = values.as_slice() else {
        return None;
    };
    let scheduler = response.scheduler.clone()?;
    valid_printer_id(*printer_id).then_some(QueueIdentity {
        scheduler,
        printer_id: *printer_id,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdministrationFailure {
    Unavailable,
    Invalid,
    Unauthorized,
    Unsupported,
    Gone,
    Collision,
    Refused,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdministrationError {
    pub kind: AdministrationFailure,
    /// Creation was confirmed, but reading back the new queue did not finish.
    pub created: bool,
    /// Opaque helper/scheduler detail, bounded by the helper's receipt.
    pub detail: String,
}

fn failure(kind: AdministrationFailure) -> AdministrationError {
    AdministrationError {
        kind,
        created: false,
        detail: String::new(),
    }
}

fn authorization_failure(error: crate::process::RunFailure) -> AdministrationError {
    use crate::process::RunFailure;
    failure(match error {
        // spawn failed before pkexec could run, so no helper mutation occurred.
        RunFailure::NotStarted => AdministrationFailure::Unavailable,
        RunFailure::Started(Error::Unauthorized) => AdministrationFailure::Unauthorized,
        // Once started, a missing trustworthy receipt never permits replay.
        RunFailure::Started(_) => AdministrationFailure::Uncertain,
    })
}

impl From<Error> for AdministrationError {
    fn from(error: Error) -> Self {
        failure(match error {
            Error::Invalid => AdministrationFailure::Invalid,
            Error::Unauthorized => AdministrationFailure::Unauthorized,
            Error::Unsupported => AdministrationFailure::Unsupported,
            Error::Gone => AdministrationFailure::Gone,
            Error::Refused => AdministrationFailure::Refused,
            Error::Uncertain => AdministrationFailure::Uncertain,
            _ => AdministrationFailure::Unavailable,
        })
    }
}

impl Client {
    pub fn add_printer(
        &self,
        name: &str,
        address: &str,
    ) -> Result<QueueIdentity, AdministrationError> {
        if !crate::valid_name(name) || !crate::valid_address(address) {
            return Err(failure(AdministrationFailure::Invalid));
        }
        // This read identifies the connected scheduler the helper must reach.
        // The helper checks the name is still free on its own connection.
        let response = self.request(0x4002, "/", vec![], vec![], &[], false)?;
        let scheduler = response
            .scheduler
            .ok_or_else(|| failure(AdministrationFailure::Unavailable))?;
        self.administer("create", name, &scheduler, None, address)
    }

    pub fn delete_printer(&self, printer: &Printer) -> Result<(), AdministrationError> {
        if !crate::valid_name(&printer.name) {
            return Err(failure(AdministrationFailure::Invalid));
        }
        let expected = printer
            .identity
            .as_ref()
            .ok_or_else(|| failure(AdministrationFailure::Unsupported))?;
        if !valid_printer_id(expected.printer_id) {
            return Err(failure(AdministrationFailure::Invalid));
        }
        let current = self.printer(&printer.name)?;
        if current.identity.as_ref() != Some(expected) {
            return Err(failure(AdministrationFailure::Gone));
        }
        self.administer(
            "delete",
            &printer.name,
            &expected.scheduler,
            Some(expected.printer_id),
            "",
        )
        .map(|_| ())
    }

    fn administer(
        &self,
        operation: &str,
        name: &str,
        scheduler: &SchedulerIdentity,
        printer_id: Option<u32>,
        address: &str,
    ) -> Result<QueueIdentity, AdministrationError> {
        if !self.socket().is_absolute() {
            return Err(failure(AdministrationFailure::Invalid));
        }
        if !fs::metadata(HELPER).is_ok_and(|metadata| metadata.is_file()) {
            return Err(failure(AdministrationFailure::Unsupported));
        }
        let mut command = Command::new("/usr/bin/pkexec");
        command
            .arg("--disable-internal-agent")
            .arg(HELPER)
            .arg(REQUEST_VERSION)
            .arg(operation)
            .arg(self.socket())
            .arg(scheduler.argument()?)
            .arg(name)
            .arg(printer_id.map(|id| id.to_string()).unwrap_or_default())
            .arg(address);
        let output = crate::process::run_authorized(&mut command, Duration::from_secs(135))
            .map_err(authorization_failure)?;
        parse_receipt(&output, scheduler, printer_id)
    }
}

fn parse_receipt(
    bytes: &[u8],
    scheduler: &SchedulerIdentity,
    expected: Option<u32>,
) -> Result<QueueIdentity, AdministrationError> {
    let uncertain = || failure(AdministrationFailure::Uncertain);
    if bytes.len() > 8192 {
        return Err(uncertain());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| uncertain())?;
    let (header, detail) = text.split_once('\n').ok_or_else(uncertain)?;
    let fields: Vec<_> = header.split('\t').collect();
    let ["seeddesk-printing-admin-v1", outcome, identity] = fields.as_slice() else {
        return Err(uncertain());
    };
    if detail.len() > 4096 {
        return Err(uncertain());
    }
    let kind = match *outcome {
        "ok" => {
            let printer_id = canonical_printer_id(identity).ok_or_else(uncertain)?;
            if expected.is_some_and(|expected| expected != printer_id) {
                return Err(uncertain());
            }
            return Ok(QueueIdentity {
                scheduler: scheduler.clone(),
                printer_id,
            });
        }
        "collision" => AdministrationFailure::Collision,
        "unauthorized" => AdministrationFailure::Unauthorized,
        "unsupported" => AdministrationFailure::Unsupported,
        "gone" => AdministrationFailure::Gone,
        "invalid" => AdministrationFailure::Invalid,
        "refused" => AdministrationFailure::Refused,
        "unavailable" => AdministrationFailure::Unavailable,
        "uncertain" | "created-incomplete" => AdministrationFailure::Uncertain,
        _ => return Err(uncertain()),
    };
    Err(AdministrationError {
        kind,
        created: *outcome == "created-incomplete",
        detail: detail.into(),
    })
}

/// The decimal `printer-id` the helper writes, refusing any other spelling.
fn canonical_printer_id(text: &str) -> Option<u32> {
    let value: u32 = text.parse().ok()?;
    (valid_printer_id(value) && value.to_string() == text).then_some(value)
}

#[cfg(test)]
#[path = "administration_tests.rs"]
mod tests;
