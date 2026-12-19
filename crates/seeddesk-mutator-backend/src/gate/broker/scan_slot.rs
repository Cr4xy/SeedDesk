//! Correlate a blocked gate with the shared tree-check scan. A lock record can
//! survive an unlock, and its PID belongs to the publisher's PID namespace.
//! Only the kernel can pair a waiter in this gate with a holder on this inode.

use super::inspection::{bounded_text, parse_discovery_children, process_stat_at};
use seeddesk_core::{
    beneath::open_regular_file,
    gate_history::TREE_CHECK_CACHE_DIRECTORY_NAME,
    lock_diagnostics::{read_lock_context, CrossProcessLockPurpose, LockMode, LockProvenance},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanGate {
    nonce: String,
    chat_id: String,
    attempt_id: String,
}

fn gate(shared: &Path, nonce: &str) -> Option<ScanGate> {
    let path = Path::new(TREE_CHECK_CACHE_DIRECTORY_NAME).join("tree-checks/.scan.gate");
    let (file, size) = open_regular_file(shared, &path).ok()?;
    if size > 256 {
        return None;
    }
    let gate: ScanGate = serde_json::from_reader(file.take(257)).ok()?;
    (gate.nonce == nonce
        && crate::is_chat_identity(&gate.chat_id)
        && crate::is_chat_identity(&gate.attempt_id))
    .then_some(gate)
}

/// The kernel lists the owning flock followed by its blocked requests
/// (arrows) with the same lock number. Never guess from a wait channel,
/// syscall number, descriptor number or command line.
fn contention(locks: impl Read, key: &str, candidates: &[(u32, u64)]) -> Option<(u32, u32)> {
    let mut owner = None;
    for line in BufReader::new(locks.take(4 * 1024 * 1024)).lines() {
        let line = line.ok()?;
        let mut fields = line.split_ascii_whitespace().peekable();
        let number = fields.next()?;
        let blocked = fields.next_if_eq(&"->").is_some();
        if !blocked {
            owner = None;
        }
        if fields.next() != Some("FLOCK")
            || fields.next() != Some("ADVISORY")
            || fields.next() != Some("WRITE")
        {
            continue;
        }
        let pid = fields.next()?;
        if fields.next() != Some(key) || fields.next() != Some("0") || fields.next() != Some("EOF")
        {
            continue;
        }
        let pid = pid.parse::<u32>().ok()?;
        if !blocked {
            owner = Some((number.to_owned(), pid));
        } else if let Some((id, holder)) = &owner {
            if id == number && candidates.iter().any(|&(candidate, _)| candidate == pid) {
                return Some((pid, *holder));
            }
        }
    }
    None
}

/// Sum child counters only; never expose another checkout's paths, arguments, or output.
fn work(pid: u32, ticks: u64) -> Value {
    let mut cpu = ticks;
    let mut bytes = io_bytes(pid);
    let children = File::open(format!("/proc/{pid}/task/{pid}/children"))
        .and_then(parse_discovery_children)
        .unwrap_or_default();
    for child in children.into_iter().take(64) {
        if let Ok(stat) = process_stat_at(Path::new(&format!("/proc/{child}/stat"))) {
            if stat.parent == pid {
                cpu = cpu.saturating_add(stat.cpu_ticks);
                bytes = bytes.saturating_add(io_bytes(child));
            }
        }
    }
    json!({"cpu_ticks": cpu, "io_bytes": bytes})
}

fn io_bytes(pid: u32) -> u64 {
    bounded_text(Path::new(&format!("/proc/{pid}/io")), 1024)
        .lines()
        .filter_map(|line| {
            line.strip_prefix("rchar: ")
                .or_else(|| line.strip_prefix("wchar: "))
        })
        .filter_map(|n| n.parse::<u64>().ok())
        .fold(0, u64::saturating_add)
}

pub(super) fn report(shared: &Path, candidates: &[(u32, u64)], now_ms: u64) -> Option<Value> {
    if candidates.is_empty() {
        return None;
    }
    let path = Path::new(TREE_CHECK_CACHE_DIRECTORY_NAME).join("tree-checks/.scan.lock");
    let (lock, _) = open_regular_file(shared, &path).ok()?;
    let meta = lock.metadata().ok()?;
    let key = format!(
        "{:02x}:{:02x}:{}",
        libc::major(meta.dev()),
        libc::minor(meta.dev()),
        meta.ino()
    );
    let (waiter, holder) = contention(File::open("/proc/locks").ok()?, &key, candidates)?;
    let current = process_stat_at(Path::new(&format!("/proc/{waiter}/stat"))).ok()?;
    if !candidates.contains(&(waiter, current.start_ticks)) {
        return None;
    }
    let acquisition = read_lock_context(&lock).ok()??;
    if acquisition.uid != meta.uid()
        || acquisition.purpose != CrossProcessLockPurpose::AcceptanceCpuWork
        || acquisition.mode != LockMode::Exclusive
        || acquisition.provenance != LockProvenance::ForkInheritedProcessTreeOrigin
    {
        return None;
    }
    // A fork can retain the open file description after its origin died.
    // Never use a PID from an advisory file as a host process to inspect.
    let stat_path = format!("/proc/{holder}/stat");
    let stat = process_stat_at(Path::new(&stat_path));
    let (alive, counters) = match stat {
        Ok(stat) if stat.start_ticks == acquisition.start_ticks => {
            let status = bounded_text(Path::new(&format!("/proc/{holder}/status")), 8192);
            let inner = status
                .lines()
                .find_map(|s| s.strip_prefix("NSpid:"))?
                .split_ascii_whitespace()
                .next_back()?
                .parse::<u32>()
                .ok()?;
            if inner != acquisition.pid {
                return None;
            }
            let counters = work(holder, stat.cpu_ticks);
            if process_stat_at(Path::new(&stat_path)).ok()?.start_ticks != stat.start_ticks {
                return None;
            }
            (!matches!(stat.state.as_str(), "Z" | "X"), counters)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (false, Value::Null),
        _ => return None,
    };
    let label = gate(shared, &acquisition.nonce);
    if read_lock_context(&lock).ok()?? != acquisition {
        return None;
    }
    let seconds = now_ms.saturating_sub(acquisition.acquired_unix_ms) / 1000;
    let by = label.as_ref().map_or_else(
        || "another scan".to_owned(),
        |g| format!("attempt {} of chat {}", g.attempt_id, g.chat_id),
    );
    let summary = if alive {
        format!("Tree check waiting for the shared scan slot, held by {by} for {seconds} s.")
    } else {
        format!(
            "Tree check waiting for the shared scan slot. The acquiring process for {by} is gone."
        )
    };
    Some(json!({
        "state": "queued", "waiter_pid": waiter, "summary": summary,
        "purpose": acquisition.purpose.as_str(), "acquired_unix_ms": acquisition.acquired_unix_ms,
        "held_seconds": seconds, "holder_alive": alive,
        "chat_id": label.as_ref().map(|g| &g.chat_id), "attempt_id": label.as_ref().map(|g| &g.attempt_id),
        "progress": {"acquisition": acquisition.nonce, "work": counters},
    }))
}
