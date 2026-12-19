//! Explicit, sessionless cost observation. Never called by normal Settings.
//! No remote session, discovery, pairing, file approval or transfer is offered.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

use serde::Serialize;

const COUNTER_LIMIT: u64 = 256 * 1024;
pub(super) const ARGUMENT: &str = "--obex-cost-diagnostic";
pub(super) const WORKER_ARGUMENT: &str = "--obex-cost-worker";

/// The launcher exercises the same exact-image/OwnedChild boundary as normal
/// exchange. Its child does all provider work and emits the final JSON record.
pub(super) fn run_launcher() -> Result<(), String> {
    use seeddesk_app_storage::owned_child::{CommandSpec, OwnedChild};
    let mut specification = CommandSpec::new("/proc/self/exe").map_err(|e| e.to_string())?;
    specification
        .arg(WORKER_ARGUMENT)
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    let mut child = OwnedChild::spawn(specification).map_err(|e| e.to_string())?;
    // wait consumes the creator's terminal result and joins it, including on
    // error. Retrying cannot produce a new authenticated reap receipt.
    let status = child.wait().map_err(|error| {
        format!("The diagnostic helper ended without a confirmed reap receipt: {error}")
    })?;
    if status.success() {
        Ok(())
    } else {
        Err("The cost diagnostic did not finish successfully; inspect its JSON record.".into())
    }
}

pub(super) fn run_worker() -> Result<(), String> {
    use super::owned_provider::{self, DiagnosticAgent, DiagnosticIdentity};
    use seeddesk_app_services::obex_protocol::RequestId;
    let began = Instant::now();
    let mut phases = Vec::new();
    let mut samples = Vec::new();
    let helper = ProcessProbe::open(std::process::id()).map_err(|e| e.to_string())?;
    let baseline = helper.sample();
    let load = load_context();
    let frequency = clock_ticks().map_err(counter_error);
    let mut provider = owned_provider::prepare_diagnostic(RequestId {
        owner: u64::from(std::process::id()),
        serial: 1,
    })
    .map_err(|e| e.to_string())?;
    let mut agent: Option<DiagnosticAgent> = None;
    let operation = (|| -> Result<(), String> {
        eprintln!("settings: starting the owned sessionless OBEX cost diagnostic.");
        let mut connection = provider.start_diagnostic()?;
        phases.push(serde_json::json!({"phase":"owned_name_bound","elapsed_us":began.elapsed().as_micros()}));
        let identity = provider.diagnostic_identity();
        let probes: Vec<_> = [("bus", identity.bus_pid), ("provider", identity.daemon_pid)]
            .into_iter()
            .map(|(name, pid)| {
                (
                    name,
                    pid.ok_or_else(|| "The owned process observation is absent.".to_owned())
                        .and_then(|pid| ProcessProbe::open(pid).map_err(counter_error)),
                )
            })
            .collect();
        let daemon = probes
            .iter()
            .find(|(name, _)| *name == "provider")
            .and_then(|(_, probe)| probe.as_ref().ok())
            .ok_or("The actual provider process could not be observed.")?;
        verify_account_and_namespaces(&helper, daemon)?;
        connection.register()?;
        agent = Some(connection);
        phases.push(serde_json::json!({"phase":"rejecting_agent_registered","elapsed_us":began.elapsed().as_micros()}));
        for phase in ["registered_sessionless", "unregistered_sessionless"] {
            if phase == "unregistered_sessionless" {
                agent
                    .as_mut()
                    .expect("diagnostic agent retained")
                    .unregister()?;
                phases.push(serde_json::json!({"phase":"agent_unregistered","elapsed_us":began.elapsed().as_micros()}));
            }
            eprintln!("settings: observing {phase} for 15 seconds.");
            let start = Instant::now();
            for second in 0..=15u64 {
                let deadline = start + Duration::from_secs(second);
                while Instant::now() < deadline {
                    agent
                        .as_mut()
                        .expect("diagnostic agent retained")
                        .poll(deadline.saturating_duration_since(Instant::now()))?;
                }
                let processes = std::iter::once(("helper", Ok::<_, String>(helper.sample())))
                    .chain(probes.iter().map(|(name, probe)| {
                        (
                            *name,
                            probe
                                .as_ref()
                                .map(ProcessProbe::sample)
                                .map_err(Clone::clone),
                        )
                    }))
                    .collect::<BTreeMap<_, _>>();
                samples.push(serde_json::json!({"phase":phase,"elapsed_us":began.elapsed().as_micros(),"processes":processes}));
                if provider.profile_log().state == owned_provider::ProfileLogState::Collision {
                    return Err("The installed provider reported a profile collision; this is failed-start cost evidence.".into());
                }
            }
        }
        Ok(())
    })();
    let identity = provider.diagnostic_identity();
    // Capture profile_log() before settle(), which consumes the live log reader.
    let profile = provider.profile_log();
    drop(agent); // The diagnostic never admitted a stream or source session.
    eprintln!("settings: reaping the owned diagnostic processes and cleaning empty staging.");
    // This one-shot diagnostic retains its owner through the real attempt and
    // report. A failed child receipt or storage cleanup is a failed diagnostic,
    // not a timer-driven retry or a positive claim from the later Drop request.
    let cleanup = provider.settle();
    if cleanup.is_ok() {
        phases.push(serde_json::json!({"phase":"owned_children_reaped_and_empty_storage_cleaned","elapsed_us":began.elapsed().as_micros()}));
    } else if let Err(error) = &cleanup {
        eprintln!("settings: diagnostic cleanup is unconfirmed: {error}");
    }
    let DiagnosticIdentity {
        launch,
        scope,
        root,
        private_root,
        private_bus_id,
        provider: provider_id,
        bus_pid,
        daemon_pid,
    } = identity;
    let settlement = provider.settlement();
    let report = serde_json::json!({"schema":1,"mode":"owned_sessionless_reject_only","operation":operation,"cleanup":cleanup,"launch":launch,"private_root":private_root,"scope_identity":{"device":scope.device,"inode":scope.inode},"root_identity":{"device":root.device,"inode":root.inode},"private_bus_id":private_bus_id,"provider":provider_id,"bus_pid":bus_pid,"daemon_pid":daemon_pid,"clock_ticks_per_second":frequency,"load_before":load,"helper_before":baseline,"phases":phases,"samples":samples,"profile_log":{"state":format!("{:?}",profile.state),"bytes":profile.bytes,"ended":profile.ended},"settlement":{"daemon_reaped":settlement.daemon_exit.is_some(),"bus_reaped":settlement.bus_exit.is_some(),"scaffold_removed":settlement.scaffold_removed,"profile_release":format!("{:?}",settlement.profile_release)},"transfer_interoperability":"unverified","sampling_cost":"Collection wall time is recorded per sample; helper CPU includes the sampler. Context switches are not exact wakeups."});
    println!("{report}");
    if let Err(error) = cleanup {
        return Err(format!(
            "Diagnostic cleanup is unconfirmed; inspect the JSON record: {error}"
        ));
    }
    operation
}

fn load_context() -> serde_json::Value {
    let read = |path| {
        File::open(path)
            .and_then(bounded_text)
            .map_err(counter_error)
    };
    serde_json::json!({"loadavg":read("/proc/loadavg"),"cpu_pressure":read("/proc/pressure/cpu"),"memory_pressure":read("/proc/pressure/memory"),"io_pressure":read("/proc/pressure/io"),"mem_available_kib":read("/proc/meminfo").and_then(|text| parse_counters(&text,&["MemAvailable"],Some("kB")).map_err(counter_error))})
}

pub(super) fn verify_account_and_namespaces(
    helper: &ProcessProbe,
    daemon: &ProcessProbe,
) -> Result<(), String> {
    helper.verify_current().map_err(counter_error)?;
    daemon.verify_current().map_err(counter_error)?;
    let helper_credentials = helper.credentials().map_err(counter_error)?;
    let daemon_credentials = daemon.credentials().map_err(counter_error)?;
    verify_account_credentials(&helper_credentials, &daemon_credentials)?;
    if helper.namespaces().map_err(counter_error)? != daemon.namespaces().map_err(counter_error)? {
        return Err("The actual provider namespaces do not match the unprivileged helper.".into());
    }
    helper.verify_current().map_err(counter_error)?;
    daemon.verify_current().map_err(counter_error)?;
    Ok(())
}

fn verify_account_credentials(
    helper: &BTreeMap<String, Vec<u64>>,
    daemon: &BTreeMap<String, Vec<u64>>,
) -> Result<(), String> {
    if ["Uid", "Gid"].into_iter().any(|key| {
        helper
            .get(key)
            .is_none_or(|ids| ids.len() != 4 || ids[0] == 0 || ids.iter().any(|id| *id != ids[0]))
            || daemon.get(key) != helper.get(key)
    }) || ["CapEff", "CapPrm", "CapAmb"].into_iter().any(|key| {
        helper.get(key).map(Vec::as_slice) != Some(&[0])
            || daemon.get(key).map(Vec::as_slice) != Some(&[0])
    }) {
        return Err(
            "The actual provider credentials do not match an unprivileged helper account.".into(),
        );
    }
    Ok(())
}

/// A held proc directory cannot retarget a later process reusing its PID.
pub(super) struct ProcessProbe {
    pid: u32,
    directory: File,
    start_ticks: u64,
}

/// One content-free sample for an explicitly requested normal Settings check.
/// This uses the same held process/start-tick sampler as the cost diagnostic.
pub(super) fn process_sample(pid: u32) -> serde_json::Value {
    serde_json::to_value(
        ProcessProbe::open(pid)
            .map(|probe| probe.sample())
            .map_err(counter_error),
    )
    .expect("process samples contain only JSON values")
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct ProcessTicks {
    start_ticks: u64,
    user_ticks: u64,
    system_ticks: u64,
    minor_faults: u64,
    major_faults: u64,
    threads: u64,
}

#[derive(Serialize)]
struct ProcessSample {
    pid: u32,
    stat: Result<ProcessTicks, String>,
    memory_kib: Result<BTreeMap<String, u64>, String>,
    io: Result<BTreeMap<String, u64>, String>,
    status: Result<BTreeMap<String, u64>, String>,
    open_descriptors: Result<usize, String>,
    credentials: Result<BTreeMap<String, Vec<u64>>, String>,
    namespace_inodes: Result<BTreeMap<String, u64>, String>,
    security_label: Result<String, String>,
    collection_microseconds: u128,
}

impl ProcessProbe {
    pub(super) fn credentials(&self) -> io::Result<BTreeMap<String, Vec<u64>>> {
        let mut values = BTreeMap::new();
        for line in self.read("status")?.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let radix = match key {
                "Uid" | "Gid" => 10,
                "CapEff" | "CapPrm" | "CapAmb" => 16,
                _ => continue,
            };
            let numbers = value
                .split_whitespace()
                .map(|number| {
                    u64::from_str_radix(number, radix)
                        .map_err(|_| io::Error::other("The process credential receipt is invalid."))
                })
                .collect::<io::Result<Vec<_>>>()?;
            if numbers.len() != if radix == 10 { 4 } else { 1 }
                || values.insert(key.to_owned(), numbers).is_some()
            {
                return Err(io::Error::other(
                    "The process credential receipt is incomplete.",
                ));
            }
        }
        if values.len() != 5 {
            return Err(io::Error::other(
                "The process credential observations are absent.",
            ));
        }
        Ok(values)
    }

    pub(super) fn namespaces(&self) -> io::Result<BTreeMap<String, u64>> {
        ["mnt", "pid", "pid_for_children", "user"]
            .into_iter()
            .map(|name| {
                rustix::fs::statat(
                    &self.directory,
                    format!("ns/{name}"),
                    rustix::fs::AtFlags::empty(),
                )
                .map(|stat| (name.to_owned(), stat.st_ino))
                .map_err(io::Error::from)
            })
            .collect()
    }
    pub(super) fn open(pid: u32) -> io::Result<Self> {
        let directory = File::open(format!("/proc/{pid}"))?;
        if rustix::fs::fstatfs(&directory)?.f_type != rustix::fs::PROC_SUPER_MAGIC {
            return Err(io::Error::other("The process counters are not on procfs."));
        }
        let mut probe = Self {
            pid,
            directory,
            start_ticks: 0,
        };
        probe.start_ticks = parse_stat(&probe.read("stat")?, pid)?.start_ticks;
        Ok(probe)
    }

    /// Revalidate this held process incarnation. Aliveness still requires the
    /// caller's retained OwnedChild observation before and after admission.
    pub(super) fn verify_current(&self) -> io::Result<()> {
        if parse_stat(&self.read("stat")?, self.pid)?.start_ticks != self.start_ticks {
            return Err(io::Error::other("The held process incarnation changed."));
        }
        Ok(())
    }

    pub(super) fn executable_identity(&self) -> io::Result<(u64, u64)> {
        let image: File = rustix::fs::openat(
            &self.directory,
            "exe",
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?
        .into();
        let metadata = image.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other(
                "The held process image is not a regular file.",
            ));
        }
        Ok((metadata.dev(), metadata.ino()))
    }

    /// Observed label only; this does not grant access to any selected file.
    pub(super) fn security_label(&self) -> io::Result<String> {
        let text = self.read("attr/current")?;
        let label = text.trim_end_matches('\n');
        if label.is_empty() {
            return Err(io::Error::other("The process security label is absent."));
        }
        Ok(label.to_owned())
    }

    fn read(&self, name: &str) -> io::Result<String> {
        let file: File = rustix::fs::openat(
            &self.directory,
            name,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?
        .into();
        bounded_text(file)
    }

    fn sample(&self) -> ProcessSample {
        let began = Instant::now();
        let memory_kib = self
            .read("smaps_rollup")
            .and_then(|text| {
                parse_counters(
                    &text,
                    &[
                        "Rss",
                        "Pss",
                        "Private_Clean",
                        "Private_Dirty",
                        "Swap",
                        "SwapPss",
                    ],
                    Some("kB"),
                )
            })
            .map_err(counter_error);
        let io = self
            .read("io")
            .and_then(|text| {
                parse_counters(
                    &text,
                    &[
                        "rchar",
                        "wchar",
                        "syscr",
                        "syscw",
                        "read_bytes",
                        "write_bytes",
                        "cancelled_write_bytes",
                    ],
                    None,
                )
            })
            .map_err(counter_error);
        let status = self
            .read("status")
            .and_then(|text| {
                parse_counters(
                    &text,
                    &["voluntary_ctxt_switches", "nonvoluntary_ctxt_switches"],
                    None,
                )
            })
            .map_err(counter_error);
        let open_descriptors =
            // descriptor-path: in-process lists this process's own held directory
            fs::read_dir(format!("/proc/self/fd/{}/fd", self.directory.as_raw_fd()))
                .and_then(|mut entries| {
                    entries.try_fold(0usize, |count, entry| entry.map(|_| count + 1))
                })
                .map_err(counter_error);
        let stat = self
            .read("stat")
            .and_then(|text| {
                let stat = parse_stat(&text, self.pid)?;
                if stat.start_ticks != self.start_ticks {
                    return Err(io::Error::other("The process counter identity changed."));
                }
                Ok(stat)
            })
            .map_err(counter_error);
        ProcessSample {
            pid: self.pid,
            stat,
            memory_kib,
            io,
            status,
            open_descriptors,
            credentials: self.credentials().map_err(counter_error),
            namespace_inodes: self.namespaces().map_err(counter_error),
            security_label: self.security_label().map_err(counter_error),
            collection_microseconds: began.elapsed().as_micros(),
        }
    }
}

fn counter_error(error: io::Error) -> String {
    format!("unavailable: {error}")
}

fn bounded_text(file: File) -> io::Result<String> {
    let mut text = String::new();
    file.take(COUNTER_LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > COUNTER_LIMIT {
        return Err(io::Error::other(
            "A process counter exceeded its metadata bound.",
        ));
    }
    Ok(text)
}

fn parse_stat(text: &str, pid: u32) -> io::Result<ProcessTicks> {
    let invalid = || io::Error::other("The process stat receipt is incomplete or invalid.");
    let (identity, tail) = text.rsplit_once(')').ok_or_else(invalid)?;
    let (number, _) = identity.split_once(" (").ok_or_else(invalid)?;
    if number.parse::<u32>().ok() != Some(pid) {
        return Err(invalid());
    }
    let fields: Vec<_> = tail.split_whitespace().collect();
    let number = |index: usize| {
        fields
            .get(index)
            .and_then(|field| field.parse::<u64>().ok())
            .ok_or_else(invalid)
    };
    Ok(ProcessTicks {
        minor_faults: number(7)?,
        major_faults: number(9)?,
        user_ticks: number(11)?,
        system_ticks: number(12)?,
        threads: number(17)?,
        start_ticks: number(19)?,
    })
}

/// Read only named numeric fields. Absent counters remain absent, never zero.
fn parse_counters(
    text: &str,
    names: &[&str],
    unit: Option<&str>,
) -> io::Result<BTreeMap<String, u64>> {
    let mut values = BTreeMap::new();
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !names.contains(&name) {
            continue;
        }
        let mut fields = value.split_whitespace();
        let number = fields
            .next()
            .and_then(|field| field.parse::<u64>().ok())
            .ok_or_else(|| io::Error::other("A process counter is not an unsigned integer."))?;
        if fields.next() != unit
            || fields.next().is_some()
            || values.insert(name.to_owned(), number).is_some()
        {
            return Err(io::Error::other(
                "A process counter has an invalid unit or duplicate field.",
            ));
        }
    }
    if values.is_empty() {
        return Err(io::Error::other(
            "The requested process counters are absent.",
        ));
    }
    Ok(values)
}

fn clock_ticks() -> io::Result<u64> {
    let bytes = fs::read("/proc/self/auxv")?;
    parse_clock_ticks(&bytes)
}

fn parse_clock_ticks(bytes: &[u8]) -> io::Result<u64> {
    // Linux auxv AT_CLKTCK (17) uses native word-sized entries; avoid assuming 100 Hz.
    let word = std::mem::size_of::<usize>();
    if !bytes.len().is_multiple_of(2 * word) {
        return Err(io::Error::other(
            "The process auxiliary vector is incomplete.",
        ));
    }
    for pair in bytes.chunks_exact(2 * word) {
        let key = usize::from_ne_bytes(pair[..word].try_into().expect("native auxiliary key"));
        let value = usize::from_ne_bytes(pair[word..].try_into().expect("native auxiliary value"));
        if key == 0 {
            break;
        }
        if key == 17 && value > 0 {
            return Ok(value as u64);
        }
    }
    Err(io::Error::other(
        "The kernel clock-tick frequency is unavailable.",
    ))
}

#[cfg(test)]
#[path = "diagnostic_tests.rs"]
mod tests;
