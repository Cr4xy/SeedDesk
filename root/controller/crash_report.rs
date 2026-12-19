//! Bounded system diagnostics. No account installation or home is inspected.
use anyhow::{ensure, Context, Result};
use rustix::{
    fs::{fcntl_getfl, fcntl_setfl, OFlags},
    process::{kill_process_group, waitid, Pid, Signal, WaitId, WaitIdOptions},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self},
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

const BYTE_LIMIT: usize = 1024 * 1024;
const TIME_LIMIT: Duration = Duration::from_secs(30);
const ENUMERATION_LIMIT: usize = 16384;
const REPORTS: &str = "/var/lib/seeddesk/crash-reports";

#[derive(Clone, Copy, Debug)]
enum Source {
    Unit,
    Journal,
    Coredump,
    Sessions,
    ActiveVt,
    Boot,
    DeviceHolders,
}
impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Unit => "unit.txt",
            Self::Journal => "journal.txt",
            Self::Coredump => "coredump.txt",
            Self::Sessions => "sessions.txt",
            Self::ActiveVt => "active-vt.txt",
            Self::Boot => "boot-id.txt",
            Self::DeviceHolders => "device-holders.json",
        }
    }
    fn command(self) -> Option<(&'static str, &'static [&'static str])> {
        match self {
            Self::Unit => Some((
                "/usr/bin/systemctl",
                &["show", "seeddesk.service", "--no-pager"],
            )),
            Self::Journal => Some((
                "/usr/bin/journalctl",
                &[
                    "--identifier=seeddesk",
                    "--no-pager",
                    "--output=short-precise",
                    "--lines=10000",
                    "--since=-1hour",
                ],
            )),
            Self::Coredump => Some((
                "/usr/bin/coredumpctl",
                &[
                    "info",
                    "--no-pager",
                    "--since=-1hour",
                    "COREDUMP_COMM=seeddesk",
                ],
            )),
            Self::Sessions => Some(("/usr/bin/loginctl", &["list-sessions", "--no-pager"])),
            _ => None,
        }
    }
    fn path(self) -> Option<&'static str> {
        match self {
            Self::ActiveVt => Some("/sys/class/tty/tty0/active"),
            Self::Boot => Some("/proc/sys/kernel/random/boot_id"),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
    timed_out: bool,
    failed: bool,
}
trait Collector {
    fn collect(&mut self, source: Source) -> Capture;
}

fn drain(input: &mut impl Read, bytes: &mut Vec<u8>, limit: usize) -> io::Result<(bool, bool)> {
    let mut buffer = [0; 8192];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return Ok((true, false)),
            Ok(count) => {
                let keep = count.min(limit.saturating_sub(bytes.len()));
                bytes.extend_from_slice(&buffer[..keep]);
                if keep != count {
                    return Ok((false, true));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok((false, false)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

struct ChildGroup(Child);
impl Drop for ChildGroup {
    fn drop(&mut self) {
        // WNOWAIT pins the leader until this cleanup has ended its descendants.
        let _ = kill_process_group(Pid::from_child(&self.0), Signal::KILL);
        let _ = self.0.wait();
    }
}

fn completed(child: &Child) -> io::Result<Option<bool>> {
    Ok(waitid(
        WaitId::Pid(Pid::from_child(child)),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    )?
    .map(|status| status.exit_status() == Some(0)))
}

fn command_capture(program: &str, arguments: &[&str], limit: usize) -> Result<Capture> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    unsafe {
        command.pre_exec(crate::process::close_descriptors);
    }
    let mut child = ChildGroup(command.spawn()?);
    let mut stdout = child.0.stdout.take().context("missing diagnostic output")?;
    let mut stderr = child
        .0
        .stderr
        .take()
        .context("missing diagnostic error output")?;
    for fd in [stdout.as_fd(), stderr.as_fd()] {
        ensure!(
            fcntl_getfl(fd)
                .and_then(|flags| fcntl_setfl(fd, flags | OFlags::NONBLOCK))
                .is_ok(),
            "could not bound the diagnostic output"
        );
    }
    let exit = seeddesk_root_wait::Process::of_child(&child.0)?;
    let bound = crate::clock::Watchdog::named("root crash report").within(TIME_LIMIT);
    let stdout_fd = stdout.as_fd().try_clone_to_owned()?;
    let stderr_fd = stderr.as_fd().try_clone_to_owned()?;
    collect_pipes(
        &mut stdout,
        &mut stderr,
        limit,
        || completed(&child.0),
        |out_end, err_end| {
            let mut fds = vec![(exit.as_fd(), seeddesk_root_wait::Interest::Readable)];
            if !out_end {
                fds.push((stdout_fd.as_fd(), seeddesk_root_wait::Interest::Readable));
            }
            if !err_end {
                fds.push((stderr_fd.as_fd(), seeddesk_root_wait::Interest::Readable));
            }
            Ok(seeddesk_root_wait::first_ready(&fds, &bound)?.is_some())
        },
    )
}

fn collect_pipes(
    stdout: &mut impl Read,
    stderr: &mut impl Read,
    limit: usize,
    mut observe: impl FnMut() -> io::Result<Option<bool>>,
    mut wait: impl FnMut(bool, bool) -> Result<bool>,
) -> Result<Capture> {
    let mut result = Capture::default();
    let mut errors = Vec::new();
    loop {
        let ended = observe()?;
        let (out_end, out_large) = drain(stdout, &mut result.bytes, limit)?;
        let (err_end, err_large) = drain(stderr, &mut errors, 65536)?;
        result.truncated |= out_large || err_large;
        if result.truncated {
            break;
        }
        if let Some(success) = ended {
            result.failed = !success;
            break;
        }
        if !wait(out_end, err_end)? {
            result.timed_out = true;
            break;
        }
    }
    if !errors.is_empty() {
        result.bytes.extend_from_slice(b"\nTool diagnostics:\n");
        result.bytes.extend(errors);
    }
    Ok(result)
}

fn protected(path: &Path, owner: u32) -> Result<()> {
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.uid() == owner
            && metadata.mode() & 0o022 == 0
            && (metadata.is_dir() || metadata.is_file()),
        "The system diagnostic path is unprotected."
    );
    Ok(())
}

struct SystemCollector;
impl Collector for SystemCollector {
    fn collect(&mut self, source: Source) -> Capture {
        let result = if let Some((program, arguments)) = source.command() {
            (|| {
                for parent in Path::new(program).ancestors() {
                    protected(parent, 0)?;
                }
                command_capture(program, arguments, BYTE_LIMIT)
            })()
        } else if let Some(path) = source.path() {
            (|| {
                for parent in Path::new("/usr/bin/cat").ancestors() {
                    protected(parent, 0)?;
                }
                command_capture("/usr/bin/cat", &[path], 4096)
            })()
        } else {
            holders()
        };
        result.unwrap_or_else(|error: anyhow::Error| Capture {
            bytes: format!("Source unavailable: {error:#}\n").into_bytes(),
            failed: true,
            ..Capture::default()
        })
    }
}

fn holders() -> Result<Capture> {
    let watchdog = crate::clock::Watchdog::named("root device holders");
    let deadline = watchdog.deadline(Duration::from_secs(5));
    holders_at(Path::new("/proc"), || watchdog.expired(deadline))
}

fn seat_device(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    text == "/dev/tty9"
        || ["/dev/dri/card", "/dev/input/event"].iter().any(|prefix| {
            text.strip_prefix(prefix).is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
}

fn holders_at(proc_root: &Path, mut expired: impl FnMut() -> bool) -> Result<Capture> {
    let mut left = ENUMERATION_LIMIT;
    let mut truncated = false;
    let mut records = Vec::new();
    'processes: for process in fs::read_dir(proc_root)? {
        if left == 0 || expired() {
            truncated = true;
            break;
        }
        left -= 1;
        let process = match process {
            Ok(process) => process,
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        let name = process.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<i32>().ok()) else {
            continue;
        };
        let fds = match fs::read_dir(process.path().join("fd")) {
            Ok(fds) => fds,
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        let mut seen = BTreeSet::new();
        for fd in fds {
            if left == 0 || expired() {
                truncated = true;
                break 'processes;
            }
            left -= 1;
            // procfs renders kernel descriptor names without following the
            // held inode onto an account filesystem (including stalled FUSE).
            let fd = match fd {
                Ok(fd) => fd,
                Err(_) => {
                    truncated = true;
                    continue;
                }
            };
            if let Ok(device) = fs::read_link(fd.path()) {
                if seat_device(&device) && seen.insert(device.clone()) {
                    records.push(serde_json::json!({"pid":pid,"device":device}));
                }
            } else {
                truncated = true;
            }
        }
    }
    records.sort_by_key(|entry| {
        (
            entry["pid"].as_i64(),
            entry["device"].as_str().unwrap_or_default().to_owned(),
        )
    });
    let mut bytes = serde_json::to_vec_pretty(&records)?;
    truncated |= bytes.len() > BYTE_LIMIT;
    bytes.truncate(BYTE_LIMIT);
    Ok(Capture {
        bytes,
        truncated,
        timed_out: expired(),
        failed: false,
    })
}

fn publish(parent: &Path, owner: u32, collector: &mut impl Collector) -> Result<PathBuf> {
    protected(parent, owner)?;
    let path = parent.join(format!("manual-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    let mut status = BTreeMap::new();
    let mut unit = String::new();
    for source in [
        Source::Unit,
        Source::Journal,
        Source::Coredump,
        Source::Sessions,
        Source::ActiveVt,
        Source::Boot,
        Source::DeviceHolders,
    ] {
        let mut capture = collector.collect(source);
        capture.truncated |= capture.bytes.len() > BYTE_LIMIT + 65536;
        capture.bytes.truncate(BYTE_LIMIT + 65536);
        if matches!(source, Source::Unit) {
            unit = String::from_utf8_lossy(&capture.bytes).into_owned();
        }
        status.insert(source.name(), serde_json::json!({"truncated":capture.truncated,"timed_out":capture.timed_out,"unavailable":capture.failed}));
        if capture.truncated || capture.timed_out {
            capture.bytes.extend_from_slice(b"\n[SeedDesk: collection was truncated or reached its time limit; see collection.json.]\n");
        }
        write_private(&path.join(source.name()), &capture.bytes)?;
    }
    use sha2::Digest;
    let property = |name: &str| {
        unit.lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap_or_default()
    };
    let lock = sha2::Sha256::digest(include_bytes!("../Cargo.lock"));
    let summary = serde_json::json!({"run_id":path.file_name().unwrap().to_string_lossy(),
        "build_id":option_env!("SEEDDESK_BUILD_ID").unwrap_or("unknown"),"dependency_lock_id":crate::digest::hex(lock),
        "service_result":property("Result="),"exit_code":property("ExecMainCode="),"exit_status":property("ExecMainStatus="),"invocation_id":property("InvocationID=")});
    write_private(
        &path.join("summary.json"),
        &serde_json::to_vec_pretty(&summary)?,
    )?;
    write_private(
        &path.join("collection.json"),
        &serde_json::to_vec_pretty(&status)?,
    )?;
    Ok(path)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = seeddesk_root_atomic_file::Replacing::create(path)?;
    file.file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.commit_synced_with_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}

pub fn write() -> Result<PathBuf> {
    let parent = Path::new(REPORTS);
    for ancestor in parent.parent().unwrap().ancestors() {
        protected(ancestor, 0)?;
    }
    if !parent.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    publish(parent, 0, &mut SystemCollector)
}

#[cfg(test)]
#[path = "crash_report_tests.rs"]
mod tests;
