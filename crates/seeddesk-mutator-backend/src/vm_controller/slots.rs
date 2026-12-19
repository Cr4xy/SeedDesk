//! Atomic acquisition of shared VM capacity and its port allocation.

use std::{
    fs::{File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    acquire_ofd_write_lock_byte, publish_slot_context_with_provenance, read_slot_context,
    CrossProcessLockPurpose, LockProvenance,
};

use crate::vm_bridge::VmProfile;

pub(super) const SLOT_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Open-file-description lock inherited by QEMU/sandbox; closing supervisor does not release slot
/// while guest lives.
pub(super) struct HeldVmSlots {
    pub(super) file: File,
    pub(super) indexes: Vec<usize>,
}

impl HeldVmSlots {
    pub(super) fn primary_index(&self) -> usize {
        self.indexes[0]
    }

    pub(super) fn primary_number(&self) -> usize {
        self.primary_index() + 1
    }
}

// File's close-only drop deliberately preserves both inherited locks and their
// origin records. A later exclusive acquisition may replace that provenance.

/// Acquires shared VM slots for a profile or reports blockers. Reserves up to 3 slots (or all slots
/// on smaller hosts) for nested guests because an outer guest plus its child costs ~3 ordinary
/// guests.
pub(super) fn offer_for_vm_slots(
    lock_path: &Path,
    count: usize,
    required: usize,
) -> Result<std::result::Result<HeldVmSlots, String>> {
    ensure!(count > 0, "the shared VM slot count is zero");
    ensure!(
        (1..=count).contains(&required),
        "requested {required} shared VM slots from a pool of {count}"
    );
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(lock_path)
        .with_context(|| format!("open the shared VM acceptance lock {}", lock_path.display()))?;
    let mut held = HeldVmSlots {
        file,
        indexes: Vec::with_capacity(required),
    };
    let mut published = Vec::new();
    for index in 0..count {
        let offset = index as u64;
        if acquire_ofd_write_lock_byte(
            &held.file,
            offset,
            CrossProcessLockPurpose::VmInteractiveSession,
        )
        .context("offer for a shared VM acceptance slot")?
        {
            held.indexes.push(index);
            if held.indexes.len() == required {
                break;
            }
            continue;
        }
        if let Ok(Some(context)) = read_slot_context(&held.file, offset) {
            published.push(format!("slot {}: {}", index + 1, context.describe()));
        }
    }
    if held.indexes.len() == required {
        for index in &held.indexes {
            publish_slot_context_with_provenance(
                &held.file,
                *index as u64,
                CrossProcessLockPurpose::VmInteractiveSession,
                LockProvenance::ForkInheritedProcessTreeOrigin,
            )
            .context("publish the interactive VM slot acquisition record")?;
        }
        return Ok(Ok(held));
    }
    let free = held.indexes.len();
    drop(held);
    Ok(Err(format!(
        "This VM profile needs {required} of {count} shared slot(s), but only {free} are free. Requested purpose={}. Published acquisitions: {}",
        CrossProcessLockPurpose::VmInteractiveSession.as_str(),
        if published.is_empty() {
            "unavailable".to_owned()
        } else {
            published.join("; ")
        }
    )))
}

pub(super) fn slots_for_profile(profile: VmProfile, count: usize) -> usize {
    slots_for_profile_in_environment(profile, count, crate::running_inside_nested_vm())
}

pub(super) fn slots_for_profile_in_environment(
    profile: VmProfile,
    count: usize,
    already_nested: bool,
) -> usize {
    if profile == VmProfile::Nested && !already_nested {
        count.clamp(1, 3)
    } else {
        1
    }
}
pub(super) fn slot_port(slot: usize, base: u16, span: u16) -> Result<u16> {
    let start = u32::from(base) + (slot as u32) * u32::from(span);
    for step in 0..span {
        let candidate = u16::try_from(start + u32::from(step)).context("slot port overflow")?;
        if std::net::TcpListener::bind(("127.0.0.1", candidate)).is_ok() {
            return Ok(candidate);
        }
    }
    let end = start + u32::from(span);
    let tables: Vec<Vec<u8>> = TCP_TABLES
        .iter()
        .filter_map(|table| std::fs::read(table).ok())
        .collect();
    let others = other_accounts_holding(&tables, start..end, unsafe { libc::geteuid() });
    if !others.is_empty() {
        let names: Vec<String> = others.iter().map(u32::to_string).collect();
        bail!(
            "VM acceptance slot {}'s forwarding ports {start}-{} are held by another account on this \
             machine (UID {}), not by a guest of this one; the guest cannot start in this range until \
             that account releases them",
            slot + 1,
            end - 1,
            names.join(", ")
        )
    }
    bail!(
        "VM acceptance slot {} has no free forwarding port",
        slot + 1
    )
}

const TCP_TABLES: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];

fn other_accounts_holding(
    tables: &[Vec<u8>],
    ports: std::ops::Range<u32>,
    own: u32,
) -> std::collections::BTreeSet<u32> {
    let mut owners = std::collections::BTreeSet::new();
    for table in tables {
        for line in table.split(|byte| *byte == b'\n').skip(1) {
            let fields: Vec<&[u8]> = line
                .split(u8::is_ascii_whitespace)
                .filter(|field| !field.is_empty())
                .collect();
            let (Some(local), Some(uid)) = (fields.get(1), fields.get(7)) else {
                continue;
            };
            let Some(port) = local
                .rsplit(|byte| *byte == b':')
                .next()
                .and_then(|port| std::str::from_utf8(port).ok())
                .and_then(|port| u32::from_str_radix(port, 16).ok())
            else {
                continue;
            };
            let Some(uid) = std::str::from_utf8(uid)
                .ok()
                .and_then(|uid| uid.parse::<u32>().ok())
            else {
                continue;
            };
            if ports.contains(&port) && uid != own {
                owners.insert(uid);
            }
        }
    }
    owners
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm_bridge::VmProfile;
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    const ISOLATED_SLOT_TEST: &str = "SEEDDESK_ISOLATED_VM_SLOT_TEST";
    const ISOLATED_SLOT_ROOT: &str = "SEEDDESK_ISOLATED_VM_SLOT_TEST_ROOT";

    /// The outer harness never opens the isolated test's slot descriptors.
    /// Its children therefore cannot borrow those descriptions before exec.
    struct SlotTestProcess {
        directory: tempfile::TempDir,
        child: Child,
    }

    impl SlotTestProcess {
        fn spawn(name: &str, configure: impl FnOnce(&mut Command)) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            #[allow(clippy::disallowed_methods)]
            // atomic-write: exempt captures a child's output, read after it exits
            command
                .args(["--exact", name, "--nocapture", "--test-threads=1"])
                .env(ISOLATED_SLOT_TEST, name)
                .env(ISOLATED_SLOT_ROOT, directory.path())
                .stdin(Stdio::null())
                .stdout(File::create(directory.path().join("stdout")).unwrap())
                .stderr(File::create(directory.path().join("stderr")).unwrap())
                .process_group(0);
            configure(&mut command);
            let child = command.spawn().unwrap();
            Self { directory, child }
        }

        fn diagnostics(&self) -> String {
            use std::io::{Read, Seek, SeekFrom};
            const TAIL_BYTES: u64 = 8 * 1024;
            let mut result = String::new();
            for stream in ["stdout", "stderr"] {
                let tail = (|| -> std::io::Result<_> {
                    let mut file = File::open(self.directory.path().join(stream))?;
                    let omitted = file.metadata()?.len().saturating_sub(TAIL_BYTES);
                    file.seek(SeekFrom::Start(omitted))?;
                    let mut bytes = Vec::new();
                    file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
                    Ok((omitted != 0, bytes))
                })();
                match tail {
                    Ok((omitted, bytes)) => {
                        if omitted {
                            result.push_str(&format!(
                                "    [slot child {stream}] [earlier output omitted]\n"
                            ));
                        }
                        let text = String::from_utf8_lossy(&bytes)
                            .replace("\r\n", "\n")
                            .replace('\r', "\n");
                        for line in text.lines() {
                            result.push_str(&format!("    [slot child {stream}] {line}\n"));
                        }
                    }
                    Err(error) => result.push_str(&format!(
                        "    [slot child {stream}] could not read captured output: {error}\n"
                    )),
                }
            }
            result
        }

        fn outcome(&self, name: &str) -> Result<(), String> {
            // This bounds a stuck fixture; it is not an operation deadline.
            // A completed child is judged by its exact body and exit status.
            let deadline = crate::tests_prelude::test_deadline(
                crate::tests_prelude::TEST_LOADED_PROCESS_DEADLINE,
            );
            loop {
                let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
                let observed = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        self.child.id(),
                        &mut status,
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                    )
                };
                if observed < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::Interrupted {
                        return Err(format!(
                            "observe slot test {name}: {error}\n{}",
                            self.diagnostics()
                        ));
                    }
                } else if unsafe { status.si_pid() } != 0 {
                    if status.si_code != libc::CLD_EXITED || unsafe { status.si_status() } != 0 {
                        return Err(format!(
                            "isolated slot test {name} failed (code {}, status {})\n{}",
                            status.si_code,
                            unsafe { status.si_status() },
                            self.diagnostics(),
                        ));
                    }
                    let entered = std::fs::read(self.directory.path().join("entered"));
                    if entered.as_deref().ok() != Some(name.as_bytes()) {
                        return Err(format!(
                            "child did not enter exact slot test {name}\n{}",
                            self.diagnostics()
                        ));
                    }
                    return Ok(());
                }
                if seeddesk_test_seal::hang_guard::now() >= deadline {
                    return Err(format!(
                        "isolated slot test {name} exceeded its watchdog\n{}",
                        self.diagnostics()
                    ));
                }
                if let Ok(exit) = seeddesk_wait::Process::of_child(&self.child) {
                    let _ = exit.wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline));
                }
            }
        }
    }

    impl Drop for SlotTestProcess {
        fn drop(&mut self) {
            // WNOWAIT keeps the principal unreaped, pinning the group until
            // its signal. Retire descendants even when the test times out or
            // panics before its own helper guards unwind, then reap the child.
            unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }

    fn isolated_slot_test() -> bool {
        let thread = std::thread::current();
        let name = thread
            .name()
            .expect("a slot test has an exact libtest name");
        if std::env::var_os(ISOLATED_SLOT_TEST).as_deref() == Some(std::ffi::OsStr::new(name)) {
            let root = std::path::PathBuf::from(
                std::env::var_os(ISOLATED_SLOT_ROOT)
                    .expect("the parent owns the slot test directory"),
            );
            let mut entered = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(root.join("entered"))
                .expect("the exact child test enters once");
            entered.write_all(name.as_bytes()).unwrap();
            return true;
        }
        let child = SlotTestProcess::spawn(name, |_| {});
        let result = child.outcome(name);
        drop(child);
        result.unwrap_or_else(|detail| panic!("{detail}"));
        false
    }

    struct ForkedSlotHolder {
        pid: libc::pid_t,
        reaped: bool,
    }

    impl ForkedSlotHolder {
        fn wait(&mut self) -> libc::c_int {
            let mut status = 0;
            loop {
                let result = unsafe { libc::waitpid(self.pid, &mut status, 0) };
                if result == self.pid {
                    self.reaped = true;
                    return status;
                }
                let error = std::io::Error::last_os_error();
                assert_eq!(error.kind(), std::io::ErrorKind::Interrupted, "{error}");
            }
        }
    }

    impl Drop for ForkedSlotHolder {
        fn drop(&mut self) {
            if !self.reaped {
                unsafe { libc::kill(self.pid, libc::SIGKILL) };
                loop {
                    let result = unsafe { libc::waitpid(self.pid, std::ptr::null_mut(), 0) };
                    if result == self.pid
                        || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                    {
                        break;
                    }
                }
            }
        }
    }

    #[test]
    fn a_cloexec_slot_stays_reserved_until_its_pre_exec_fork_retires() {
        use std::io::Read;
        use std::os::unix::net::UnixStream;

        if !isolated_slot_test() {
            return;
        }
        let temporary = tempfile::tempdir().unwrap();
        let lock = temporary.path().join("slots.lock");
        let held = offer_for_vm_slots(&lock, 2, 2).unwrap().unwrap();
        let descriptor = held.file.as_raw_fd();
        let (mut parent, child) = UnixStream::pair().unwrap();
        parent
            .set_read_timeout(Some(crate::tests_prelude::test_budget(
                crate::tests_prelude::TEST_LOADED_PROCESS_DEADLINE,
            )))
            .unwrap();
        let child_fd = child.as_raw_fd();
        let parent_fd = parent.as_raw_fd();
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // No Rust allocations, locks or unwinding after a multithreaded
            // fork. Without exec, CLOEXEC descriptors remain until exit.
            unsafe {
                libc::close(parent_fd);
                let flags = libc::fcntl(descriptor, libc::F_GETFD);
                let mut ready = u8::from(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
                if libc::write(child_fd, (&raw const ready).cast(), 1) != 1 {
                    libc::_exit(91);
                }
                let received = libc::read(child_fd, (&raw mut ready).cast(), 1);
                libc::_exit(if received == 1 && ready == b'x' {
                    0
                } else {
                    92
                });
            }
        }
        let mut holder = ForkedSlotHolder { pid, reaped: false };
        drop(child);
        let mut ready = [0];
        parent.read_exact(&mut ready).unwrap();
        assert_eq!(
            ready,
            [1],
            "the child did not retain the CLOEXEC slot descriptor"
        );
        drop(held);
        assert!(
            offer_for_vm_slots(&lock, 2, 1).unwrap().is_err(),
            "closing the parent released a description still held before exec",
        );
        parent.write_all(b"x").unwrap();
        let status = holder.wait();
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
        assert!(offer_for_vm_slots(&lock, 2, 2).unwrap().is_ok());
    }

    #[test]
    fn isolated_slot_execution_requires_body_entry_and_successful_exit() {
        let thread = std::thread::current();
        let name = thread.name().unwrap();
        if std::env::var_os(ISOLATED_SLOT_TEST).as_deref() == Some(std::ffi::OsStr::new(name)) {
            assert!(isolated_slot_test());
            panic!("intentional slot child failure\r\ntest {name} ... ok");
        }
        let missing = "vm_controller::slots::tests::no_such_isolated_slot_case";
        let empty = SlotTestProcess::spawn(missing, |_| {});
        let result = empty.outcome(missing);
        drop(empty);
        assert!(result
            .unwrap_err()
            .contains("did not enter exact slot test"));
        let failed = SlotTestProcess::spawn(name, |command| {
            // The test asserts a bounded diagnostic containing its marker;
            // ambient full backtraces must not displace that controlled text.
            command
                .env("RUST_BACKTRACE", "0")
                .env("RUST_LIB_BACKTRACE", "0");
        });
        let result = failed.outcome(name);
        drop(failed);
        let detail = result.unwrap_err();
        assert!(detail.starts_with(&format!("isolated slot test {name} failed")));
        assert!(detail.contains(&format!("    [slot child stderr] test {name} ... ok")));
        assert!(!detail.lines().any(|line| line.starts_with("test ")));
    }

    struct OwnedChild(Child);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn inherited_guest_capacity_outlives_the_controller_copy_and_keeps_its_provenance() {
        if !isolated_slot_test() {
            return;
        }
        let temporary = tempfile::tempdir().unwrap();
        let lock = temporary.path().join("slots.lock");
        let held = offer_for_vm_slots(&lock, 2, 2).unwrap().unwrap();
        let descriptor = held.file.as_raw_fd();
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", "echo ready; read release"]);
        let mut command = crate::SandboxCommand::from(shell);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .hold(descriptor);
        let mut child = OwnedChild(command.spawn().unwrap());
        let mut ready = String::new();
        BufReader::new(child.0.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        // Export is child-local: a later unrelated exec still closes this FD.
        assert_ne!(
            unsafe { libc::fcntl(descriptor, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        drop(held);
        assert!(offer_for_vm_slots(&lock, 2, 1).unwrap().is_err());
        let reader = File::open(&lock).unwrap();
        for index in 0..2 {
            assert_eq!(
                read_slot_context(&reader, index)
                    .unwrap()
                    .unwrap()
                    .provenance,
                LockProvenance::ForkInheritedProcessTreeOrigin
            );
        }
        child
            .0
            .stdin
            .take()
            .unwrap()
            .write_all(b"release\n")
            .unwrap();
        assert!(child.0.wait().unwrap().success());
        assert!(offer_for_vm_slots(&lock, 2, 2).unwrap().is_ok());
    }

    #[test]
    fn the_outer_nested_profile_reserves_its_childs_shared_capacity() {
        assert_eq!(
            slots_for_profile_in_environment(VmProfile::Normal, 8, false),
            1
        );
        assert_eq!(
            slots_for_profile_in_environment(VmProfile::Nested, 8, false),
            3
        );
        assert_eq!(
            slots_for_profile_in_environment(VmProfile::Nested, 2, false),
            2
        );
        assert_eq!(
            slots_for_profile_in_environment(VmProfile::Nested, 1, false),
            1
        );
        assert_eq!(
            slots_for_profile_in_environment(VmProfile::Nested, 8, true),
            1
        );
    }

    #[test]
    fn a_multi_slot_reservation_is_atomic_and_releases_every_slot() {
        if !isolated_slot_test() {
            return;
        }
        let temporary = tempfile::tempdir().unwrap();
        let lock = temporary.path().join("slots.lock");
        let held = match offer_for_vm_slots(&lock, 4, 3).unwrap() {
            Ok(held) => held,
            Err(detail) => panic!("three initially free slots were refused: {detail}"),
        };
        let refused = match offer_for_vm_slots(&lock, 4, 2).unwrap() {
            Ok(_) => panic!("a second two-slot reservation exceeded four total slots"),
            Err(detail) => detail,
        };
        assert!(refused.contains("only 1 are free"), "{refused}");

        let fourth = match offer_for_vm_slots(&lock, 4, 1).unwrap() {
            Ok(held) => held,
            Err(detail) => panic!("the unclaimed fourth slot was lost: {detail}"),
        };
        drop(fourth);
        drop(held);
        if let Err(detail) = offer_for_vm_slots(&lock, 4, 4).unwrap() {
            panic!("four slots remained reserved after the owned leases closed: {detail}");
        }
    }

    #[test]
    fn ports_another_account_holds_are_named_by_its_uid() {
        let table = b"  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:5208 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 11 1\n\
   1: 0100007F:5209 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12 1\n\
   2: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1002        0 13 1\n"
            .to_vec();
        let six = b"  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000000000000000000000000000:520A 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1003        0 14 1\n"
            .to_vec();
        let owners = other_accounts_holding(&[table, six], 21_000..21_064, 1000);
        assert_eq!(owners.into_iter().collect::<Vec<_>>(), vec![1001, 1003]);
        assert!(other_accounts_holding(
            &[b"header\nnot a socket line\n".to_vec()],
            0..65_536,
            1000
        )
        .is_empty());
    }

    #[test]
    fn a_slot_only_ever_offers_ports_from_its_own_range() {
        let port = slot_port(2, 21_000, 64).unwrap();
        assert!(
            (21_128..21_192).contains(&port),
            "{port} left slot 3's range"
        );
    }
}
