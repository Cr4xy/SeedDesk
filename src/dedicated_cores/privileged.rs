//! Broker policy travels as CPU masks; the installed service owns every write.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    path::Path,
    time::Duration,
};

const APPLY: u8 = 30;
const RELEASE: u8 = 31;
const RETURN: u8 = 32;
const RECOVER: u8 = 33;
const BACKGROUND: u8 = 34;
const PENDING: u8 = 9;
pub(super) const MAX_CPUS: usize = 4096;
const RELEASE_WAIT: crate::clock::Watchdog =
    crate::clock::Watchdog::named("dedicated_cores.service_release");

pub(super) fn masks(masks: [&BTreeSet<u32>; 3]) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for cpus in masks {
        if cpus.len() > MAX_CPUS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "too many CPUs in a dedication",
            ));
        }
        bytes.extend_from_slice(
            &(u32::try_from(cpus.len()).expect("bounded CPU count")).to_le_bytes(),
        );
        for cpu in cpus {
            bytes.extend_from_slice(&cpu.to_le_bytes());
        }
    }
    Ok(bytes)
}

fn outcome(stream: &mut UnixStream) -> io::Result<bool> {
    let mut byte = [0];
    stream.read_exact(&mut byte)?;
    match byte[0] {
        1 => Ok(true),
        PENDING => Ok(false),
        _ => Err(io::Error::other(format!(
            "the fixed dedicated-core service refused the change (outcome {})",
            byte[0]
        ))),
    }
}

fn handle(group: &str) -> io::Result<u64> {
    group
        .strip_prefix('/')
        .and_then(|name| name.strip_prefix(super::DEDICATED_CORES_GROUP_PREFIX))
        .filter(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|number| number.parse::<u64>().ok())
        .filter(|number| *number != 0)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a service-issued dedication group",
            )
        })
}

fn apply_request(
    process: &seeddesk_wait::Process,
    start: u64,
    cpus: &BTreeSet<u32>,
    between: &BTreeSet<u32>,
    settled: &BTreeSet<u32>,
) -> io::Result<String> {
    let mut stream =
        crate::privileged_service::request(APPLY, 0, start, &[process.as_fd().as_raw_fd()])?;
    stream.write_all(&masks([cpus, between, settled])?)?;
    if !outcome(&mut stream)? {
        return Err(io::Error::other(
            "the dedicated-core service did not finish the change",
        ));
    }
    let mut bytes = [0; 8];
    stream.read_exact(&mut bytes)?;
    let number = u64::from_le_bytes(bytes);
    if number == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the service returned no dedication identity",
        ));
    }
    Ok(format!("/{}{number}", super::DEDICATED_CORES_GROUP_PREFIX))
}

fn group_of(pid: u32) -> io::Result<String> {
    let document = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
    super::hierarchy::unified_group(&document)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no unified process group"))
}

fn read_cpus(group: &str, name: &str) -> io::Result<BTreeSet<u32>> {
    let document = fs::read_to_string(
        Path::new("/sys/fs/cgroup")
            .join(group.trim_start_matches('/'))
            .join(name),
    )?;
    crate::resource_control::parse_cpu_list(&document)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[derive(Debug, PartialEq, Eq)]
enum ResizeReadback {
    Applied,
    Unchanged,
    Restore,
}

fn resize_readback(
    actual: &BTreeSet<u32>,
    actual_background: &BTreeSet<u32>,
    old: &BTreeSet<u32>,
    wanted: &BTreeSet<u32>,
    settled: &BTreeSet<u32>,
) -> ResizeReadback {
    if actual == wanted && actual_background == settled {
        ResizeReadback::Applied
    } else if actual == old {
        ResizeReadback::Unchanged
    } else {
        ResizeReadback::Restore
    }
}

pub(super) fn apply(
    pid: u32,
    start: u64,
    cpus: &BTreeSet<u32>,
    between: &BTreeSet<u32>,
    settled: &BTreeSet<u32>,
) -> io::Result<String> {
    let process = seeddesk_wait::Process::pin(pid)?
        .ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH))?;
    let origin = group_of(pid)?;
    let resizing = handle(&origin).is_ok();
    let old = if resizing {
        read_cpus(&origin, "cpuset.cpus.effective")?
    } else {
        BTreeSet::new()
    };
    let old_background = read_cpus("/seeddesk-background-work.service", "cpuset.cpus")?;
    let error = match apply_request(&process, start, cpus, between, settled) {
        Ok(group) => return Ok(group),
        Err(error) => error,
    };
    let recovery: io::Result<Option<String>> = (|| {
        if resizing {
            let actual = read_cpus(&origin, "cpuset.cpus.effective")?;
            let background_now =
                read_cpus("/seeddesk-background-work.service", "cpuset.cpus.effective")?;
            match resize_readback(&actual, &background_now, &old, cpus, settled) {
                ResizeReadback::Applied => return Ok(Some(origin)),
                ResizeReadback::Unchanged => background(&old_background)?,
                ResizeReadback::Restore => {
                    let transition = old_background
                        .intersection(&background_now)
                        .copied()
                        .filter(|cpu| !old.contains(cpu) && !actual.contains(cpu))
                        .collect();
                    apply_request(&process, start, &old, &transition, &old_background)?;
                }
            }
        } else if !process.ended()? {
            // Only the dedication that now contains this still-pinned target.
            // Other standing dedications are never included in this cleanup.
            let current = group_of(pid)?;
            if handle(&current).is_ok() && !process.ended()? {
                cleanup(&current, false)?;
                background(&old_background)?;
            }
        }
        Ok(None)
    })();
    match recovery {
        Ok(Some(group)) => Ok(group),
        Ok(None) => Err(error),
        Err(recovery) => Err(io::Error::other(format!(
            "{error}; fixed-service recovery failed: {recovery}"
        ))),
    }
}

fn finish(group: &str, operation: u8, payload: &[u8], patience: Duration) -> io::Result<()> {
    let number = handle(group)?;
    let bound = RELEASE_WAIT.within(patience);
    let directory = Path::new("/sys/fs/cgroup").join(group.trim_start_matches('/'));
    let mut previous = BTreeSet::new();
    for _ in 0..64 {
        if seeddesk_wait::Bound::remaining(&bound).is_some_and(|left| left.is_zero()) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "dedication cleanup did not finish",
            ));
        }
        let mut stream = crate::privileged_service::request(operation, 0, number, &[])?;
        stream.write_all(payload)?;
        if outcome(&mut stream)? {
            return Ok(());
        }
        let members = match fs::read_to_string(directory.join("cgroup.procs")) {
            Ok(document) => document
                .lines()
                .filter_map(|pid| pid.parse::<u32>().ok())
                .collect::<BTreeSet<_>>(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if !members.is_empty() && members == previous {
            let processes = members
                .iter()
                .map(|pid| seeddesk_wait::Process::pin(*pid))
                .collect::<io::Result<Vec<_>>>()?;
            let descriptors = processes
                .iter()
                .flatten()
                .map(|process| (process.as_fd(), seeddesk_wait::Interest::Readable))
                .collect::<Vec<_>>();
            if processes.iter().all(Option::is_some)
                && seeddesk_wait::first_ready(&descriptors, &bound)?.is_none()
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "processes in the dedication did not finish ending",
                ));
            }
        } else if members.is_empty() {
            // A cgroup can retain dying tasks between its empty process list
            // and its populated notification. Observe that kernel boundary.
            if let Ok(mut events) = File::open(directory.join("cgroup.events")) {
                let mut document = String::new();
                events.read_to_string(&mut document)?;
                if document.lines().any(|line| line == "populated 1") {
                    let _ =
                        seeddesk_wait::ready(&events, seeddesk_wait::Interest::Changed, &bound)?;
                }
            }
        }
        previous = members;
    }
    Err(io::Error::other(
        "processes kept starting inside the dedication",
    ))
}

pub(super) fn release(
    group: &str,
    between: &BTreeSet<u32>,
    settled: &BTreeSet<u32>,
) -> io::Result<()> {
    // An uncertain resize can leave the kernel ahead of the broker's plan.
    // Narrow using actual free CPUs so its known handle remains releasable.
    let available = read_cpus("/", "cpuset.cpus.effective")?;
    let mut transition: BTreeSet<_> = between.intersection(&available).copied().collect();
    if transition.is_empty() {
        transition = available;
    }
    finish(
        group,
        RELEASE,
        &masks([&BTreeSet::new(), &transition, settled])?,
        Duration::from_secs(30),
    )
}

pub(super) fn cleanup(group: &str, kill: bool) -> io::Result<()> {
    finish(
        group,
        if kill { RECOVER } else { RETURN },
        &[],
        Duration::from_secs(if kill { 5 } else { 30 }),
    )
}

pub(super) fn background(cpus: &BTreeSet<u32>) -> io::Result<()> {
    let mut stream = crate::privileged_service::request(BACKGROUND, 0, 0, &[])?;
    stream.write_all(&masks([cpus, &BTreeSet::new(), &BTreeSet::new()])?)?;
    if outcome(&mut stream)? {
        Ok(())
    } else {
        Err(io::Error::other("background CPU restoration is unfinished"))
    }
}

#[cfg(test)]
#[path = "privileged_tests.rs"]
mod tests;
