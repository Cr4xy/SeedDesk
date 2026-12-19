//! Caller-relative thread names, fenced by process births and PID namespaces.
//!
//! These facts grant no launch authority. The broker supplies its existing
//! launch-membership check on resolution and every revalidation. Only the
//! caller's exact PID namespace is supported; a different namespace is an
//! explicit refusal, never a reason to interpret a request as host IDs.

use std::{
    fs, io,
    io::Read,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};

use crate::process_facts::{self, ProcessReference};

const MAX_STATUS: u64 = 64 * 1024;
const MAX_ENTRIES: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    birth: ProcessReference,
    namespace: (u64, u64),
    names: Vec<u32>,
    tgid: u32,
}

/// Captured only after the broker authenticated the transport's caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    record: Record,
}

/// Broker-retained facts, never accepted back from a service as authority.
#[derive(Debug)]
pub struct Thread {
    process: Record,
    thread: Record,
    // A proc task directory stays attached to the original kernel task, even
    // if its numeric TID is subsequently reused within the same clock tick.
    task: fs::File,
    process_directory: fs::File,
}

impl Thread {
    pub fn host_ids(&self) -> (u32, u32) {
        (self.process.birth.pid, self.thread.birth.pid)
    }

    pub fn same_target(&self, other: &Self) -> bool {
        self.process == other.process
            && self.thread == other.thread
            && same_inode(
                &self.process_directory,
                &held_path(&other.process_directory),
            )
            .unwrap_or(false)
            && same_inode(&self.task, &held_path(&other.task)).unwrap_or(false)
    }
}

fn held_path(directory: &fs::File) -> PathBuf {
    // descriptor-path: in-process every caller reads below this process's own held directory
    PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
}

fn held_record(path: &Path, id: u32, uid: u32) -> io::Result<(Record, fs::File)> {
    let directory = fs::File::open(path)?;
    let record = read_record(&held_path(&directory), id, uid)?;
    Ok((record, directory))
}

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "caller thread authority is unavailable",
    )
}

fn field<'a>(text: &'a str, key: &str) -> io::Result<&'a str> {
    let mut values = text.lines().filter_map(|line| line.strip_prefix(key));
    let value = values.next().ok_or_else(refused)?;
    if values.next().is_some() {
        return Err(refused());
    }
    Ok(value.trim())
}

fn id(value: &str) -> io::Result<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|id| *id > 0 && *id <= i32::MAX as u32)
        .ok_or_else(refused)
}

fn read_record(path: &Path, host_id: u32, uid: u32) -> io::Result<Record> {
    let before = process_facts::reference(path, host_id)?.ok_or_else(refused)?;
    if before.start_ticks == 0 {
        return Err(refused());
    }
    let mut status = String::new();
    fs::File::open(path.join("status"))?
        .take(MAX_STATUS + 1)
        .read_to_string(&mut status)?;
    if status.len() as u64 > MAX_STATUS || id(field(&status, "Pid:")?)? != host_id {
        return Err(refused());
    }
    let uids = field(&status, "Uid:")?
        .split_whitespace()
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| refused())?;
    if uids.len() != 4 || uids.iter().any(|actual| *actual != uid) {
        return Err(refused());
    }
    let names = field(&status, "NSpid:")?
        .split_whitespace()
        .map(id)
        .collect::<io::Result<Vec<_>>>()?;
    if names.is_empty() || names.len() > 32 || names.first() != Some(&host_id) {
        return Err(refused());
    }
    let namespace = fs::metadata(path.join("ns/pid"))?;
    let record = Record {
        birth: before,
        namespace: (namespace.dev(), namespace.ino()),
        names,
        tgid: id(field(&status, "Tgid:")?)?,
    };
    if process_facts::reference(path, host_id)? != Some(before) {
        return Err(refused());
    }
    Ok(record)
}

pub fn capture_caller(root: &Path, uid: u32, birth: ProcessReference) -> io::Result<Caller> {
    let record = read_record(&root.join(birth.pid.to_string()), birth.pid, uid)?;
    if record.birth != birth || record.tgid != birth.pid {
        return Err(refused());
    }
    Ok(Caller { record })
}

pub fn validate_caller(root: &Path, uid: u32, caller: &Caller) -> io::Result<()> {
    if capture_caller(root, uid, caller.record.birth)? != *caller {
        return Err(refused());
    }
    Ok(())
}

fn names_in(path: &Path) -> io::Result<Vec<u32>> {
    let mut result = Vec::new();
    for (count, entry) in fs::read_dir(path)?.enumerate() {
        if count == MAX_ENTRIES {
            return Err(refused());
        }
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str().and_then(|name| id(name).ok()) {
            result.push(name);
        }
    }
    Ok(result)
}

fn caller_name(record: &Record, caller: &Caller, name: u32) -> bool {
    record.namespace == caller.record.namespace
        && record.names.len() == caller.record.names.len()
        && record.names.last() == Some(&name)
}

pub fn resolve(
    root: &Path,
    uid: u32,
    caller: &Caller,
    namespace_process: u64,
    namespace_thread: u64,
    mut same_launch: impl FnMut(u32) -> bool,
) -> io::Result<Thread> {
    let process_name = u32::try_from(namespace_process)
        .ok()
        .filter(|id| *id > 0 && *id <= i32::MAX as u32)
        .ok_or_else(refused)?;
    let thread_name = u32::try_from(namespace_thread)
        .ok()
        .filter(|id| *id > 0 && *id <= i32::MAX as u32)
        .ok_or_else(refused)?;
    validate_caller(root, uid, caller)?;
    let mut process = None;
    for pid in names_in(root)? {
        let Ok((record, directory)) = held_record(&root.join(pid.to_string()), pid, uid) else {
            continue;
        };
        if record.tgid == pid
            && caller_name(&record, caller, process_name)
            && process.replace((record, directory)).is_some()
        {
            return Err(refused());
        }
    }
    let (process, process_directory) = process.ok_or_else(refused)?;
    if !same_launch(process.birth.pid) {
        return Err(refused());
    }
    let tasks = held_path(&process_directory).join("task");
    let mut thread = None;
    for tid in names_in(&tasks)? {
        let Ok((record, directory)) = held_record(&tasks.join(tid.to_string()), tid, uid) else {
            continue;
        };
        if record.tgid == process.birth.pid
            && caller_name(&record, caller, thread_name)
            && thread.replace((record, directory)).is_some()
        {
            return Err(refused());
        }
    }
    let (thread, task) = thread.ok_or_else(refused)?;
    let proof = Thread {
        process,
        thread,
        task,
        process_directory,
    };
    validate_thread(root, uid, caller, &proof, same_launch)?;
    Ok(proof)
}

pub fn validate_thread(
    root: &Path,
    uid: u32,
    caller: &Caller,
    thread: &Thread,
    mut same_launch: impl FnMut(u32) -> bool,
) -> io::Result<()> {
    validate_caller(root, uid, caller)?;
    let (pid, tid) = thread.host_ids();
    let process_path = root.join(pid.to_string());
    if !same_launch(pid)
        || read_record(&held_path(&thread.process_directory), pid, uid)? != thread.process
        || !same_inode(&thread.process_directory, &process_path)?
        || read_record(&held_path(&thread.task), tid, uid)? != thread.thread
        || !same_inode(
            &thread.task,
            &process_path.join("task").join(tid.to_string()),
        )?
        || thread.thread.tgid != pid
    {
        return Err(refused());
    }
    Ok(())
}

fn same_inode(held: &fs::File, current: &Path) -> io::Result<bool> {
    let held = held.metadata()?;
    let current = fs::metadata(current)?;
    Ok(held.dev() == current.dev() && held.ino() == current.ino())
}

#[cfg(test)]
#[path = "thread_facts_tests.rs"]
mod tests;
