//! On-demand Linux shell-job inspection, never a whole /proc scan.
use seeddesk_wait::{self as wait, Interest, Now};
use std::io;
use std::os::fd::{AsFd, OwnedFd};

pub struct Source {
    pub pid: u32,
    pub process: OwnedFd,
    pub master: OwnedFd,
    pub command: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Facts {
    parent: u32,
    group: i32,
    session: i32,
    birth: u64,
    state: u8,
}
fn facts(text: &str) -> io::Result<Facts> {
    let tail = text
        .rsplit_once(") ")
        .ok_or_else(|| io::Error::other("Unreadable process state."))?
        .1;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let number = |at: usize| {
        fields
            .get(at)
            .ok_or_else(|| io::Error::other("Incomplete process state."))
    };
    let bad = |_| io::Error::other("Invalid process state.");
    Ok(Facts {
        state: number(0)?
            .as_bytes()
            .first()
            .copied()
            .ok_or_else(|| io::Error::other("Missing process state."))?,
        parent: number(1)?.parse().map_err(bad)?,
        group: number(2)?.parse().map_err(bad)?,
        session: number(3)?.parse().map_err(bad)?,
        birth: number(19)?.parse().map_err(bad)?,
    })
}
fn eligible_job(child: &Facts, shell: &Facts, parent: u32) -> bool {
    child.parent == parent
        && child.session == shell.session
        && child.group != shell.group
        && !matches!(child.state, b'Z' | b'X')
}
fn read_facts(pid: u32) -> io::Result<Facts> {
    facts(&std::fs::read_to_string(format!("/proc/{pid}/stat"))?)
}
fn name(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "A program".into())
}
fn child_jobs(
    children: &str,
    shell: &Facts,
    parent: u32,
    mut read: impl FnMut(u32) -> io::Result<Facts>,
    mut label: impl FnMut(u32) -> String,
) -> io::Result<Vec<String>> {
    let mut jobs = Vec::new();
    for child in children.split_whitespace() {
        let child: u32 = child
            .parse()
            .map_err(|_| io::Error::other("Unreadable shell child."))?;
        let state = match read(child) {
            Ok(state) => state,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if eligible_job(&state, shell, parent) {
            let program = label(child);
            let after = match read(child) {
                Ok(after) => after,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if after.birth == state.birth && eligible_job(&after, shell, parent) {
                jobs.push(program);
            }
        }
    }
    Ok(jobs)
}
impl Source {
    pub fn inspect(self) -> io::Result<Option<String>> {
        let ended = || wait::ready(&self.process, Interest::Readable, &Now);
        if ended()? {
            return Ok(None);
        }
        let group = rustix::termios::tcgetpgrp(self.master.as_fd())?
            .as_raw_nonzero()
            .get();
        if self.command || group != self.pid as i32 {
            return Ok(Some(name(group as u32)));
        }
        let shell = read_facts(self.pid)?;
        let children =
            std::fs::read_to_string(format!("/proc/{}/task/{}/children", self.pid, self.pid))?;
        let jobs = child_jobs(&children, &shell, self.pid, read_facts, name)?;
        // The pidfd and birth/session facts fence both the observation and
        // the result. A shell gone during the read grants no close authority.
        let after = read_facts(self.pid)?;
        if ended()? || after.birth != shell.birth || after.session != shell.session {
            return Err(io::Error::other(
                "The shell changed while its jobs were being checked. Close again to check it.",
            ));
        }
        Ok((!jobs.is_empty()).then(|| jobs.join(", ")))
    }
}

#[cfg(test)]
#[path = "close_job_tests.rs"]
mod tests;
