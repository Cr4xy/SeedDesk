//! Bounded host processes, streams, QMP transport, and sanitization.

use std::{
    fs::{self},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::Command,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

use super::guest::MAX_GUEST_READ_BYTES;
use super::request::VmRequestStop;
use super::run_record::process_start_ticks;

pub(super) const QMP_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) fn qmp_exchange(socket: &Path, execute: &str, arguments: Value) -> Result<Value> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("connect to QMP at {}", socket.display()))?;
    stream
        .set_read_timeout(Some(QMP_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(QMP_TIMEOUT)))
        .context("bound the QMP exchange")?;
    let mut reader = BufReader::new(stream.try_clone().context("clone the QMP stream")?);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .context("read the QMP greeting")?;
    writeln!(stream, "{}", json!({"execute": "qmp_capabilities"}))
        .context("negotiate QMP capabilities")?;
    loop {
        line.clear();
        let read = reader.read_line(&mut line).context("read a QMP answer")?;
        ensure!(read > 0, "QMP closed before negotiating capabilities");
        let value: Value = serde_json::from_str(&line).context("decode a QMP answer")?;
        if value.get("error").is_some() {
            bail!("QMP refused capability negotiation");
        }
        if value.get("return").is_some() {
            break;
        }
    }
    let mut request = json!({"execute": execute});
    if !arguments.is_null() {
        request["arguments"] = arguments;
    }
    writeln!(stream, "{request}").with_context(|| format!("send QMP {execute}"))?;
    loop {
        line.clear();
        let read = reader.read_line(&mut line).context("read a QMP answer")?;
        ensure!(read > 0, "QMP closed before answering {execute}");
        let value: Value = serde_json::from_str(&line).context("decode a QMP answer")?;
        if let Some(error) = value.get("error") {
            bail!("QMP {execute} failed: {}", bounded(&error.to_string(), 512));
        }
        if value.get("return").is_some() {
            return Ok(value);
        }
    }
}
pub(super) fn emulator_identity_has_ended(pid: u32, start_ticks: u64) -> bool {
    match process_start_ticks(pid) {
        Some(ticks) if ticks == start_ticks => fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                let tail = &stat[stat.rfind(')')? + 1..];
                tail.split_whitespace().next().map(|state| state == "Z")
            })
            .unwrap_or(true),
        _ => true,
    }
}
/// Redacts absolute host paths before messages enter a model's context so host layout is never
/// disclosed, while preserving error text so failures are not mistaken for empty guest output.
pub fn without_host_paths(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut characters = text.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if character != '/' {
            cleaned.push(character);
            continue;
        }
        // A lone separator inside a word — `and/or` — is not a path. A `/`
        // that begins a token and is followed by a path character is.
        let begins_token = index == 0
            || text[..index]
                .chars()
                .next_back()
                .is_some_and(|previous| !previous.is_alphanumeric());
        let followed = characters
            .peek()
            .is_some_and(|(_, next)| next.is_alphanumeric() || *next == '.' || *next == '_');
        if !(begins_token && followed) {
            cleaned.push(character);
            continue;
        }
        // Exempts `/dev/kvm` because it is a stable capability name needed for actionable
        // acceleration errors without leaking host layout; no other device path may cross this
        // boundary.
        if text[index..]
            .strip_prefix("/dev/kvm")
            .is_some_and(|suffix| {
                suffix.is_empty()
                    || suffix.chars().next().is_some_and(|next| {
                        next.is_whitespace()
                            || matches!(next, '.' | ',' | ';' | ':' | ')' | ']' | '"' | '\'')
                    })
            })
        {
            cleaned.push(character);
            continue;
        }
        cleaned.push_str("<path>");
        while characters
            .peek()
            .is_some_and(|(_, next)| !next.is_whitespace() && *next != '"' && *next != '\'')
        {
            characters.next();
        }
    }
    cleaned
}

/// Collapses whitespace into one line capped at `limit` bytes so multi-line errors cannot split a
/// diagnostic record into unattributed lines.
pub(super) fn one_line(text: &str, limit: usize) -> String {
    bounded(
        &text.split_whitespace().collect::<Vec<_>>().join(" "),
        limit,
    )
}

pub(super) fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

pub(super) use crate::workspace::CapturedCommandOutput;

pub(super) fn run_with_timeout(
    command: Command,
    timeout: Duration,
    what: &str,
) -> Result<std::process::Output> {
    run_with_timeout_or_stop(command, timeout, what, None)
}

/// Needs own procfs because planning resolves held cache FDs via /proc/<own-pid>/fd.
pub(super) fn run_with_own_proc_timeout(
    command: Command,
    timeout: Duration,
    what: &str,
) -> Result<std::process::Output> {
    Ok(crate::workspace::capture_command_with_input_and_own_proc(
        &command,
        what,
        &[],
        host_command_capture_policy(timeout, MAX_GUEST_READ_BYTES, 64 * 1024),
        crate::workspace::AuxiliaryDescriptors::default(),
        || Ok(()),
    )?
    .output)
}

/// Needs own PID-namespace procfs because Bubblewrap reads /proc/<child> when binding passed FDs.
pub(super) fn run_with_descriptors_timeout(
    command: Command,
    opened: &[(std::os::fd::BorrowedFd<'_>, seeddesk_core::spawner::Slot)],
    timeout: Duration,
    what: &str,
) -> Result<std::process::Output> {
    Ok(crate::workspace::capture_command_with_input_and_own_proc(
        &command,
        what,
        &[],
        host_command_capture_policy(timeout, MAX_GUEST_READ_BYTES, 64 * 1024),
        crate::workspace::AuxiliaryDescriptors::opened(opened),
        || Ok(()),
    )?
    .output)
}

pub(super) fn run_with_timeout_or_stop(
    command: Command,
    timeout: Duration,
    what: &str,
    stop: Option<VmRequestStop<'_>>,
) -> Result<std::process::Output> {
    Ok(run_with_timeout_capture_or_stop(command, timeout, what, stop)?.output)
}

pub(super) fn run_with_timeout_capture_or_stop(
    command: Command,
    timeout: Duration,
    what: &str,
    stop: Option<VmRequestStop<'_>>,
) -> Result<CapturedCommandOutput> {
    run_with_input_timeout_capture_or_stop(
        command,
        &[],
        timeout,
        what,
        MAX_GUEST_READ_BYTES,
        64 * 1024,
        stop,
    )
}

/// Run one command with a bounded byte string on stdin. This is used only by
/// the explicit guest exchange tools; ordinary SSH calls still pass an empty
/// input and cannot accidentally inherit the controller's stdin.
pub(super) fn run_with_input_timeout(
    command: Command,
    input: &[u8],
    timeout: Duration,
    what: &str,
) -> Result<std::process::Output> {
    Ok(run_with_input_timeout_capture(
        command,
        input,
        timeout,
        what,
        MAX_GUEST_READ_BYTES,
        64 * 1024,
    )?
    .output)
}

pub(super) fn run_with_timeout_capture(
    command: Command,
    timeout: Duration,
    what: &str,
    stdout_limit: u64,
    stderr_limit: u64,
) -> Result<CapturedCommandOutput> {
    run_with_input_timeout_capture_or_stop(
        command,
        &[],
        timeout,
        what,
        stdout_limit,
        stderr_limit,
        None,
    )
}

pub(super) fn run_with_input_timeout_capture(
    command: Command,
    input: &[u8],
    timeout: Duration,
    what: &str,
    stdout_limit: u64,
    stderr_limit: u64,
) -> Result<CapturedCommandOutput> {
    run_with_input_timeout_capture_or_stop(
        command,
        input,
        timeout,
        what,
        stdout_limit,
        stderr_limit,
        None,
    )
}

const VM_HOST_COMMAND: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_host_command");

fn host_command_capture_policy(
    timeout: Duration,
    stdout_limit: u64,
    stderr_limit: u64,
) -> crate::workspace::CommandCapturePolicy {
    crate::workspace::CommandCapturePolicy {
        watchdog: VM_HOST_COMMAND,
        timeout,
        stdout_limit: usize::try_from(stdout_limit).unwrap_or(usize::MAX),
        stderr_limit: usize::try_from(stderr_limit).unwrap_or(usize::MAX),
    }
}

pub(super) fn run_with_input_timeout_capture_or_stop(
    command: Command,
    input: &[u8],
    timeout: Duration,
    what: &str,
    stdout_limit: u64,
    stderr_limit: u64,
    stop: Option<VmRequestStop<'_>>,
) -> Result<CapturedCommandOutput> {
    crate::workspace::capture_command_with_input(
        &command,
        what,
        input,
        host_command_capture_policy(timeout, stdout_limit, stderr_limit),
        crate::workspace::AuxiliaryDescriptors::default(),
        || {
            ensure!(
                !stop.is_some_and(VmRequestStop::stopped),
                "the VM call was cancelled while the operation was running"
            );
            Ok(())
        },
    )
}
pub(super) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn now_unix_ms() -> u64 {
    seeddesk_core::clock::wall_unix_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_answer_never_carries_the_hosts_own_directory_layout() {
        let cleaned = without_host_paths(
            "read the guest screen dump /home/someone/projects/SeedDesk/.git/seeddesk/vm/x.ppm: \
             No such file",
        );
        assert!(!cleaned.contains("/home/"), "{cleaned}");
        assert!(cleaned.contains("read the guest screen dump"), "{cleaned}");
        assert!(cleaned.contains("No such file"), "{cleaned}");
        assert!(cleaned.contains("<path>"), "{cleaned}");

        assert_eq!(without_host_paths("and/or"), "and/or");
        assert_eq!(without_host_paths("a / b"), "a / b");
        assert_eq!(
            without_host_paths("quoted \"/tmp/x\" ends"),
            "quoted \"<path>\" ends"
        );
        assert_eq!(
            without_host_paths("this machine has no usable /dev/kvm"),
            "this machine has no usable /dev/kvm"
        );
        assert_eq!(
            without_host_paths("do not expose /dev/kvm/private"),
            "do not expose <path>"
        );
        assert_eq!(without_host_paths("nothing here"), "nothing here");
    }
}
