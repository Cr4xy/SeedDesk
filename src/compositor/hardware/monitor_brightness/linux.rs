use super::{codec, topology, Binding, Failure, Guard, Reading, Transport};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

const HELPER_MODE: &str = "--seeddesk-monitor-brightness-v1";
const MAX_PACKET: u64 = 4096;
const CALL: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.monitor_brightness_call");
const REAP: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.monitor_brightness_reap");
const SETTLE: crate::clock::Timer = crate::clock::Timer::named("broker.monitor_brightness_settle");
const CALL_LIMIT: Duration = Duration::from_secs(4);
const REAP_LIMIT: Duration = Duration::from_millis(100);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HelperRequest {
    target: crate::desktop_protocol::PhysicalOutputTarget,
    bus: u32,
    connector_inode: (u64, u64),
    adapter_inode: (u64, u64),
    /// None gets brightness; Some sets only brightness within the last range.
    write: Option<(u16, u16)>,
}

impl HelperRequest {
    fn binding(&self) -> Result<Binding, Failure> {
        let found = topology::discover_at(Path::new("/sys"), std::slice::from_ref(&self.target))?;
        let binding = found.into_iter().next().ok_or(Failure::Changed)?;
        if binding.bus != self.bus
            || binding.connector_inode != self.connector_inode
            || binding.adapter_inode != self.adapter_inode
        {
            return Err(Failure::Changed);
        }
        Ok(binding)
    }
}

#[derive(Default)]
pub(super) struct LinuxTransport {
    child: Option<Child>,
}

impl LinuxTransport {
    fn transfer(
        &mut self,
        binding: &Binding,
        write: Option<(u16, u16)>,
        guard: &Guard,
    ) -> Result<Reading, Failure> {
        if self.quarantined() {
            return Err(Failure::Busy);
        }
        guard.check()?;
        let request = HelperRequest {
            target: binding.target.clone(),
            bus: binding.bus,
            connector_inode: binding.connector_inode,
            adapter_inode: binding.adapter_inode,
            write,
        };
        let mut packet = serde_json::to_vec(&request).map_err(|_| Failure::Reply)?;
        if packet.len() as u64 >= MAX_PACKET {
            return Err(Failure::Reply);
        }
        packet.push(b'\n');
        let executable = std::env::current_exe().map_err(|_| Failure::Unavailable)?;
        guard.check()?;
        let mut command = Command::new(executable);
        command
            .arg(HELPER_MODE)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let parent = unsafe { libc::getpid() };
        unsafe {
            command.pre_exec(move || {
                // Async-signal-safe syscalls only, after stdio redirection.
                // CLOEXEC on every other descriptor also closes any unrelated
                // inherited lifetime lease when this fixed helper executes.
                if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 4u32) < 0
                    || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0
                    || libc::getppid() != parent
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = seeddesk_core::descriptor_limit::for_child(&mut command)
            .spawn()
            .map_err(|_| Failure::Unavailable)?;
        self.child = Some(child);
        // Use a nonblocking pipe and one shared deadline so even input
        // delivery cannot hang this worker.
        let deadline = CALL.within(CALL_LIMIT);
        let result = (|| {
            let child = self.child.as_mut().unwrap();
            let mut stdin = child.stdin.take().ok_or(Failure::Io)?;
            unsafe {
                let flags = libc::fcntl(stdin.as_raw_fd(), libc::F_GETFL);
                if flags < 0
                    || libc::fcntl(stdin.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
                {
                    return Err(Failure::Io);
                }
                let stdout = child.stdout.as_ref().ok_or(Failure::Io)?.as_raw_fd();
                let flags = libc::fcntl(stdout, libc::F_GETFL);
                if flags < 0 || libc::fcntl(stdout, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    return Err(Failure::Io);
                }
            }
            let mut offset = 0;
            while offset < packet.len() {
                guard.check()?;
                let event = seeddesk_wait::first_ready(
                    &[
                        (stdin.as_fd(), seeddesk_wait::Interest::Writable),
                        (guard.wake.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    &deadline,
                )
                .map_err(|_| Failure::Io)?;
                match event {
                    None => return Err(Failure::Timeout),
                    Some(1) => {
                        let _ = guard.wake.clear();
                        guard.check()?;
                    }
                    Some(_) => match stdin.write(&packet[offset..]) {
                        Ok(0) => return Err(Failure::Io),
                        Ok(written) => offset += written,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(_) => return Err(Failure::Io),
                    },
                }
            }
            drop(stdin);
            let process = seeddesk_wait::Process::of_child(child).map_err(|_| Failure::Io)?;
            loop {
                guard.check()?;
                match seeddesk_wait::first_ready(
                    &[
                        (process.as_fd(), seeddesk_wait::Interest::Readable),
                        (guard.wake.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    &deadline,
                )
                .map_err(|_| Failure::Io)?
                {
                    None => return Err(Failure::Timeout),
                    Some(1) => {
                        let _ = guard.wake.clear();
                    }
                    Some(_) => break,
                }
            }
            let status = child.wait().map_err(|_| Failure::Io)?;
            guard.check()?;
            if !status.success() {
                return Err(match status.code() {
                    Some(3) => Failure::Changed,
                    Some(4) => Failure::Unavailable,
                    Some(5) => Failure::Reply,
                    _ => Failure::Io,
                });
            }
            // Do not wait for EOF: an unrelated concurrent fork can retain
            // a pipe writer until its exec, even after this child has died.
            // Its one atomic 11-byte reply is already in the pipe at exit.
            read_reply(&mut child.stdout.take().ok_or(Failure::Io)?)
        })();
        // An exited child is reaped at once. On failure request termination,
        // then wait only briefly. A surviving kernel call remains owned here.
        if self
            .child
            .as_mut()
            .is_some_and(|child| child.try_wait().ok().flatten().is_some())
        {
            self.child.take();
        } else {
            self.terminate();
        }
        result
    }

    fn terminate(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            if seeddesk_wait::child_exit(child, &REAP.within(REAP_LIMIT))
                .ok()
                .flatten()
                .is_some()
            {
                self.child.take();
            }
        }
    }
}

fn read_reply(reader: &mut impl Read) -> Result<Reading, Failure> {
    let mut reply = [0; 12];
    let length = reader.read(&mut reply).map_err(|_| Failure::Reply)?;
    codec::brightness_reply(&reply[..length]).map_err(|_| Failure::Reply)
}

impl Transport for LinuxTransport {
    fn read(&mut self, binding: &Binding, guard: &Guard) -> Result<Reading, Failure> {
        self.transfer(binding, None, guard)
    }

    fn write(
        &mut self,
        binding: &Binding,
        level: u16,
        maximum: u16,
        guard: &Guard,
    ) -> Result<Reading, Failure> {
        codec::set_brightness(level, maximum).map_err(|_| Failure::Reply)?;
        self.transfer(binding, Some((level, maximum)), guard)
    }

    fn quarantined(&mut self) -> bool {
        if self
            .child
            .as_mut()
            .is_some_and(|child| child.try_wait().ok().flatten().is_some())
        {
            self.child.take();
        }
        self.child.is_some()
    }

    fn wait(&mut self, wake: &seeddesk_wait::Wake) -> std::io::Result<()> {
        if let Some(child) = &self.child {
            let process = seeddesk_wait::Process::of_child(child)?;
            seeddesk_wait::first_ready(
                &[
                    (process.as_fd(), seeddesk_wait::Interest::Readable),
                    (wake.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                &seeddesk_wait::Forever,
            )?;
            // Death frees the one retained helper, but schedules no scan or
            // write. Only a new explicit refresh can make controls writable.
            self.quarantined();
            Ok(())
        } else {
            seeddesk_wait::ready(
                wake,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            )
            .map(|_| ())
        }
    }
}

impl Drop for LinuxTransport {
    fn drop(&mut self) {
        self.terminate();
        if let Some(mut child) = self.child.take() {
            // Only the isolated worker waits here, without a join on shutdown.
            // Keep ownership until a kernel transfer that ignored SIGKILL ends;
            // no retry, replacement worker, or background polling is spawned.
            if let Ok(process) = seeddesk_wait::Process::of_child(&child) {
                if process.wait(&seeddesk_wait::Forever).unwrap_or(false) {
                    let _ = child.wait();
                }
            }
        }
    }
}

/// Fixed early mode in the broker executable, before opening a desktop. Runs
/// with ordinary account credentials and opens only a validated DRM DDC bus.
pub(super) fn run_helper() -> i32 {
    let result = (|| {
        let request = read_request(&mut std::io::stdin().lock())?;
        let binding = request.binding()?;
        let mut wire = LinuxWire::open(&binding)?;
        let reply = execute(&mut wire, &binding.edid, request.write, || {
            request.binding().map(|_| ())
        })?;
        std::io::stdout()
            .lock()
            .write_all(&reply)
            .map_err(|_| Failure::Io)?;
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(Failure::Changed) => 3,
        Err(Failure::Unavailable) => 4,
        Err(Failure::Reply) => 5,
        Err(_) => 6,
    }
}

fn read_request(reader: &mut impl BufRead) -> Result<HelperRequest, Failure> {
    let mut bytes = Vec::new();
    // One compact JSON line is a complete request. EOF is not framing:
    // another thread's fork can retain a pipe writer until its exec.
    reader
        .take(MAX_PACKET + 1)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| Failure::Io)?;
    if bytes.len() as u64 > MAX_PACKET || bytes.last() != Some(&b'\n') {
        return Err(Failure::Reply);
    }
    serde_json::from_slice(&bytes).map_err(|_| Failure::Reply)
}

trait Wire {
    fn exchange(&mut self, address: u16, write: &[u8], read: &mut [u8]) -> Result<(), Failure>;
    fn settle(&mut self, milliseconds: u64) -> Result<(), Failure>;
}

struct LinuxWire(File);

impl LinuxWire {
    fn open(binding: &Binding) -> Result<Self, Failure> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(format!("/dev/i2c-{}", binding.bus))
            .map_err(|_| Failure::Unavailable)?;
        let metadata = file.metadata().map_err(|_| Failure::Io)?;
        if !metadata.file_type().is_char_device()
            || libc::major(metadata.rdev()) != 89
            || libc::minor(metadata.rdev()) != binding.bus
        {
            return Err(Failure::Changed);
        }
        let mut functions: libc::c_ulong = 0;
        // I2C_FUNCS reads capability only; no adapter-global timeout or retry
        // policy is ever changed. I2C_RDWR uses these fixed addresses below.
        if unsafe { libc::ioctl(file.as_raw_fd(), 0x0705, &mut functions) } < 0
            || functions & 1 == 0
        {
            return Err(Failure::Unavailable);
        }
        Ok(Self(file))
    }
}

#[repr(C)]
struct I2cMessage {
    address: u16,
    flags: u16,
    length: u16,
    buffer: *mut u8,
}
#[repr(C)]
struct I2cTransfer {
    messages: *mut I2cMessage,
    count: u32,
}

impl Wire for LinuxWire {
    fn exchange(&mut self, address: u16, write: &[u8], read: &mut [u8]) -> Result<(), Failure> {
        if ![0x30, 0x37, 0x50].contains(&address) || write.len() > 7 || read.len() > 128 {
            return Err(Failure::Reply);
        }
        let mut messages = Vec::with_capacity(2);
        if !write.is_empty() {
            messages.push(I2cMessage {
                address,
                flags: 0,
                length: write.len() as u16,
                buffer: write.as_ptr().cast_mut(),
            });
        }
        if !read.is_empty() {
            messages.push(I2cMessage {
                address,
                flags: 1,
                length: read.len() as u16,
                buffer: read.as_mut_ptr(),
            });
        }
        if messages.is_empty() {
            return Err(Failure::Reply);
        }
        let mut transfer = I2cTransfer {
            messages: messages.as_mut_ptr(),
            count: messages.len() as u32,
        };
        // All pointers borrow their buffers for this synchronous ioctl. No
        // pointer, address, or flags are supplied by a generation.
        let completed = unsafe { libc::ioctl(self.0.as_raw_fd(), 0x0707, &mut transfer) };
        if completed != messages.len() as i32 {
            return Err(Failure::Io);
        }
        Ok(())
    }

    #[allow(clippy::disallowed_methods)]
    fn settle(&mut self, milliseconds: u64) -> Result<(), Failure> {
        // sleep: exempt DDC/CI gives no ready event; its minimum Get/Set
        // processing interval must pass before another request is sent.
        seeddesk_wait::pause(
            &SETTLE.until(crate::clock::behaviour() + Duration::from_millis(milliseconds)),
        )
        .map_err(|_| Failure::Io)
    }
}

fn verify_edid(wire: &mut impl Wire, expected: &[u8]) -> Result<(), Failure> {
    if expected.is_empty() || expected.len() > 32768 || !expected.len().is_multiple_of(128) {
        return Err(Failure::Changed);
    }
    for (index, block) in expected.as_chunks::<128>().0.iter().enumerate() {
        if index >= 2 && index % 2 == 0 {
            wire.exchange(0x30, &[(index / 2) as u8], &mut [])?;
        }
        let mut observed = [0; 128];
        let result = wire.exchange(0x50, &[if index % 2 == 0 { 0 } else { 128 }], &mut observed);
        if result.is_err() || observed != *block {
            if index >= 2 {
                let _ = wire.exchange(0x30, &[0], &mut []);
            }
            return Err(Failure::Changed);
        }
    }
    // Restore only the E-DDC address pointer this identity read used, so the
    // ordinary kernel EDID reader starts from the base segment afterwards.
    if expected.len() > 256 {
        wire.exchange(0x30, &[0], &mut [])?;
    }
    Ok(())
}

fn get(wire: &mut impl Wire) -> Result<[u8; 11], Failure> {
    wire.exchange(0x37, &codec::get_brightness(), &mut [])?;
    wire.settle(40)?;
    let mut reply = [0; 11];
    wire.exchange(0x37, &[], &mut reply)?;
    codec::brightness_reply(&reply).map_err(|_| Failure::Reply)?;
    Ok(reply)
}

fn execute(
    wire: &mut impl Wire,
    edid: &[u8],
    write: Option<(u16, u16)>,
    mut revalidate: impl FnMut() -> Result<(), Failure>,
) -> Result<[u8; 11], Failure> {
    revalidate()?;
    verify_edid(wire, edid)?;
    let before = get(wire)?;
    if let Some((level, maximum)) = write {
        if codec::brightness_reply(&before)
            .map_err(|_| Failure::Reply)?
            .maximum
            != maximum
        {
            return Err(Failure::Changed);
        }
        revalidate()?;
        verify_edid(wire, edid)?;
        wire.exchange(
            0x37,
            &codec::set_brightness(level, maximum).map_err(|_| Failure::Reply)?,
            &mut [],
        )?;
        wire.settle(50)?;
        revalidate()?;
        verify_edid(wire, edid)?;
        let after = get(wire)?;
        revalidate()?;
        verify_edid(wire, edid)?;
        let reading = codec::brightness_reply(&after).map_err(|_| Failure::Reply)?;
        if reading.level != level || reading.maximum != maximum {
            return Err(Failure::Reply);
        }
        Ok(after)
    } else {
        revalidate()?;
        verify_edid(wire, edid)?;
        Ok(before)
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
