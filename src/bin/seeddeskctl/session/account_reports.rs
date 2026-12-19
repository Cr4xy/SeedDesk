//! Account evidence collected only with the account's own read authority.
use anyhow::{ensure, Context, Result};
use seeddesk::{
    locations::{self, RuntimeLocations},
    runtime_trust::{verify_entry, RuntimeEntry},
};
use std::{
    fs::{self, File},
    os::fd::AsFd,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    time::Duration,
};
const WATCH: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("account_broker.crash_report");
const MAX_EVIDENCE: usize = 262144;
const MAX_REPORTS: usize = 32;
const RETENTION: Duration = Duration::from_secs(30 * 86400);

fn expired_reports(
    mut reports: Vec<(std::time::SystemTime, PathBuf)>,
    keep: usize,
    now: std::time::SystemTime,
) -> Vec<PathBuf> {
    reports.sort();
    let excess = reports.len().saturating_sub(keep);
    reports
        .into_iter()
        .enumerate()
        .filter_map(|(index, (modified, path))| {
            (index < excess
                || now
                    .duration_since(modified)
                    .is_ok_and(|age| age > RETENTION))
            .then_some(path)
        })
        .collect()
}
fn retain(
    layout: &RuntimeLocations,
    directory: &Path,
    keep: usize,
    now: std::time::SystemTime,
) -> Result<()> {
    let mut reports = Vec::new();
    for (index, entry) in fs::read_dir(directory)?.take(4097).enumerate() {
        ensure!(
            index < 4096,
            "account report retention inventory exceeded its bound"
        );
        let entry = entry?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok_and(|id| !id.is_nil()))
        {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if !metadata.is_dir() {
            continue;
        }
        verify_entry(layout, &entry.path(), RuntimeEntry::Directory)?;
        reports.push((metadata.modified()?, entry.path()));
    }
    for report in expired_reports(reports, keep, now) {
        // remove_dir_all does not follow symlinks in the account-owned report.
        fs::remove_dir_all(report)?;
    }
    Ok(())
}
fn write_evidence(path: &Path, mut command: Command, budget: Duration) -> Result<()> {
    let collected = crate::process::bounded_command_output(
        &mut command,
        "collect account crash evidence",
        budget,
        MAX_EVIDENCE,
        16384,
        None,
    );
    let bytes = match collected {
        Ok(output) => {
            let mut bytes = output.stdout;
            bytes.extend_from_slice(b"\n--- command result ---\n");
            bytes.extend_from_slice(output.status.to_string().as_bytes());
            bytes.extend_from_slice(b"\n");
            bytes.extend(output.stderr);
            bytes
        }
        Err(error) => format!("Evidence unavailable or truncated at its collection limit (262144 stdout bytes, 16384 stderr bytes): {error:#}\n").into_bytes(),
    };
    seeddesk::runtime_installation::write_private_file(path, bytes)?;
    Ok(())
}
fn belongs_to_adm(groups: &[String]) -> bool {
    groups.iter().any(|name| name == "adm")
}
#[derive(Clone, Debug)]
pub(super) struct LaunchEvidence {
    boot_id: Option<String>,
    launch_unix_seconds: u64,
    broker_build_id: String,
    build_id_status: BuildIdStatus,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum BuildIdStatus {
    Observed,
    ExitedBeforeCapture,
    ProcessImageUnreadable,
    Unstamped,
    MalformedStamp,
}

fn process_build_identity(
    mut exited: impl FnMut() -> std::io::Result<bool>,
    open: impl FnOnce() -> std::io::Result<File>,
) -> (String, BuildIdStatus) {
    use seeddesk::build_identity::{stamped_build_id_of, UNIDENTIFIED_BUILD_ID};
    let unknown = |status| (UNIDENTIFIED_BUILD_ID.to_owned(), status);
    match exited() {
        Ok(false) => {}
        Ok(true) => return unknown(BuildIdStatus::ExitedBeforeCapture),
        Err(_) => return unknown(BuildIdStatus::ProcessImageUnreadable),
    }
    let image = open();
    // Check even if procfs failed, so an observed exit has its own reason.
    match exited() {
        Ok(false) => {}
        Ok(true) => return unknown(BuildIdStatus::ExitedBeforeCapture),
        Err(_) => return unknown(BuildIdStatus::ProcessImageUnreadable),
    }
    let Ok(image) = image else {
        return unknown(BuildIdStatus::ProcessImageUnreadable);
    };
    match stamped_build_id_of(&image) {
        Ok(Some(identity)) if identity != UNIDENTIFIED_BUILD_ID => {
            (identity, BuildIdStatus::Observed)
        }
        Ok(_) => unknown(BuildIdStatus::Unstamped),
        Err(_) => unknown(BuildIdStatus::MalformedStamp),
    }
}

impl LaunchEvidence {
    pub(super) fn capture(now: std::time::SystemTime) -> Self {
        Self {
            broker_build_id: seeddesk::build_identity::UNIDENTIFIED_BUILD_ID.to_owned(),
            build_id_status: BuildIdStatus::ProcessImageUnreadable,
            boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .ok()
                .map(|id| id.trim().to_owned())
                .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil())),
            launch_unix_seconds: now
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }
    pub(super) fn observe_broker(&mut self, pid: u32, pidfd: &impl AsFd) {
        let (identity, status) = process_build_identity(
            || {
                seeddesk_wait::ready(
                    pidfd,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Now,
                )
            },
            || File::open(format!("/proc/{pid}/exe")),
        );
        self.broker_build_id = identity;
        self.build_id_status = status;
    }
}
fn evidence_commands(
    uid: u32,
    pid: u32,
    scope: &Path,
    launch: &LaunchEvidence,
    has_adm: bool,
) -> Result<Option<Vec<(&'static str, Command)>>> {
    let Some(boot) = launch.boot_id.as_deref() else {
        return Ok(None);
    };
    let since = format!("--since=@{}", launch.launch_unix_seconds);
    let mut journal = Command::new(crate::preflight::host::JOURNALCTL_PATH);
    journal.args([
        "--no-pager",
        "--output=short-precise",
        "--lines=2000",
        &format!("--boot={boot}"),
        &since,
        &format!("_UID={uid}"),
        &format!("_PID={pid}"),
    ]);
    let mut commands = vec![("user-journal.txt", journal)];
    if has_adm {
        let unit = scope
            .file_name()
            .and_then(|name| name.to_str())
            .context("the adopted login scope has no unit")?;
        let mut journal = Command::new(crate::preflight::host::JOURNALCTL_PATH);
        journal.args([
            "--no-pager",
            "--output=short-precise",
            "--lines=2000",
            &format!("--boot={boot}"),
            &since,
            &format!("_SYSTEMD_UNIT={unit}"),
        ]);
        commands.push(("system-journal.txt", journal));
    }
    let mut core = Command::new(crate::preflight::host::COREDUMPCTL_PATH);
    core.args([
        "info",
        "--no-pager",
        &format!("_BOOT_ID={boot}"),
        &since,
        &format!("COREDUMP_PID={pid}"),
        &format!("COREDUMP_UID={uid}"),
    ]);
    commands.push(("coredump.txt", core));
    Ok(Some(commands))
}
fn report_summary(
    pid: u32,
    uid: u32,
    invocation: &str,
    run: &str,
    status: ExitStatus,
    watchdog: bool,
    launch: &LaunchEvidence,
) -> serde_json::Value {
    serde_json::json!({
        "schema":1, "run_id":run, "pid":pid, "uid":uid, "invocation_id":invocation, "build_id":launch.broker_build_id,
        "build_id_status":launch.build_id_status, "collector_build_id":seeddesk::build_id(),
        "boot_id":launch.boot_id, "launch_unix_seconds":launch.launch_unix_seconds,
        "exit_status":status.code(), "signal":status.signal(), "watchdog":watchdog,
        "retention":{"maximum_reports":MAX_REPORTS,"maximum_days":30},
        "evidence_limits":{"stdout_bytes":MAX_EVIDENCE,"stderr_bytes":16384,"root_bytes":131072},
        "truncation":"Oversized or timed-out collection is explicitly reported in that evidence file; no partial command output is silently accepted.",
        "root_evidence":"Only registered exit facts and DRM/input device holders; no root journal or memory."
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect(
    layout: &RuntimeLocations,
    pid: u32,
    invocation: &str,
    scope: &Path,
    run: &str,
    status: ExitStatus,
    watchdog: bool,
    launch: &LaunchEvidence,
) -> Result<()> {
    let uid = layout.uid();
    ensure!(
        uid == unsafe { libc::geteuid() },
        "crash evidence belongs to another account"
    );
    seeddesk::runtime_installation::prepare_storage(layout)?;
    let reports = layout.resolve(locations::REPORT_DIRECTORY);
    verify_entry(layout, &reports, RuntimeEntry::Directory)?;
    retain(layout, &reports, MAX_REPORTS - 1, WATCH.wall())?;
    ensure!(
        !uuid::Uuid::parse_str(run)?.is_nil(),
        "crash report has no run identity"
    );
    let report = reports.join(run);
    fs::DirBuilder::new().mode(0o700).create(&report)?;
    fs::set_permissions(&report, fs::Permissions::from_mode(0o700))?;
    verify_entry(layout, &report, RuntimeEntry::Directory)?;
    let deadline = WATCH.deadline(Duration::from_secs(20));
    seeddesk::runtime_installation::write_private_file(
        report.join("summary.json"),
        serde_json::to_vec_pretty(&report_summary(
            pid, uid, invocation, run, status, watchdog, launch,
        ))?,
    )?;
    // The privileged service records the seat's device holders as this exit
    // left them and answers with that same bounded record.
    match seeddesk::privileged_service::broker_exit_report(pid, status.into_raw(), watchdog) {
        Ok(Some(bytes)) => {
            let document: serde_json::Value = serde_json::from_slice(&bytes)?;
            ensure!(
                document["pid"] == pid && document["uid"] == uid,
                "fixed exit evidence belongs to another broker"
            );
            seeddesk::runtime_installation::write_private_file(
                report.join("privileged-device-holders.json"),
                bytes,
            )?;
        }
        outcome => {
            let reason = match outcome {
                Err(error) => {
                    format!("The privileged service's device-holder evidence is missing: {error}\n")
                }
                _ => "The privileged service recorded no device-holder evidence for this exit.\n"
                    .to_owned(),
            };
            seeddesk::runtime_installation::write_private_file(
                report.join("privileged-evidence-missing.txt"),
                reason.into_bytes(),
            )?;
        }
    }
    let remaining = || {
        deadline
            .saturating_duration_since(WATCH.now())
            .min(Duration::from_secs(5))
    };
    let mut groups = Command::new("/usr/bin/id");
    groups.arg("-Gn");
    let memberships = crate::process::bounded_command_output(
        &mut groups,
        "read account report groups",
        remaining(),
        4096,
        4096,
        None,
    )
    .ok()
    .filter(|o| o.status.success())
    .map(|o| {
        String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    let has_adm = belongs_to_adm(&memberships);
    seeddesk::runtime_installation::write_private_file(
        report.join("coverage.txt"),
        if has_adm {
            "Account journal, system journal allowed by adm, own core and fixed root device-holder evidence. Command failures below remain explicit.\n"
        } else {
            "System-journal lines are missing because this account has no adm membership. Account journal, own core and fixed root device-holder evidence remain available; individual command failures are explicit.\n"
        },
    )?;
    match evidence_commands(uid, pid, scope, launch, has_adm)? {
        Some(commands) => {
            for (name, command) in commands {
                write_evidence(&report.join(name), command, remaining())?;
            }
        }
        None => {
            for name in ["user-journal.txt", "system-journal.txt", "coredump.txt"] {
                seeddesk::runtime_installation::write_private_file(report.join(name), b"Evidence unavailable: the broker launch had no boot identity. No historical query was made.\n")?;
            }
        }
    }
    if has_adm {
        seeddesk::runtime_installation::write_private_file(report.join("scope-context.txt"), b"The system journal is scope context and can include other members of the adopted login scope.\n")?;
    }
    seeddesk::runtime_installation::write_private_file(
        report.join("boot-id.txt"),
        launch
            .boot_id
            .as_deref()
            .unwrap_or("Boot identity unavailable at launch.\n"),
    )?;
    seeddesk::runtime_installation::write_private_file(
        report.join("active-vt.txt"),
        fs::read("/sys/class/tty/tty0/active").unwrap_or_default(),
    )?;
    eprintln!(
        "seeddesk: account broker crash report: {}",
        report.display()
    );
    retain(layout, &reports, MAX_REPORTS, WATCH.wall())?;
    super::service::write_automatic_report_completion(
        run,
        Some(invocation),
        &mut std::io::stderr().lock(),
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_historical_query_is_bounded_to_the_captured_launch() {
        let launch = LaunchEvidence {
            boot_id: Some("12345678-1234-4234-8234-123456789abc".into()),
            launch_unix_seconds: 1234567,
            broker_build_id: "broker-B".into(),
            build_id_status: BuildIdStatus::Observed,
        };
        let commands = evidence_commands(
            1000,
            321,
            Path::new("/scope/session-7.scope"),
            &launch,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(commands.len(), 3);
        for (name, command) in commands {
            let args = command
                .get_args()
                .map(|value| value.to_str().unwrap())
                .collect::<Vec<_>>();
            assert!(args.contains(&"--since=@1234567"), "{name}: {args:?}");
            if name == "coredump.txt" {
                assert!(args.contains(&"_BOOT_ID=12345678-1234-4234-8234-123456789abc"));
                assert!(args.contains(&"COREDUMP_UID=1000"));
                assert!(args.contains(&"COREDUMP_PID=321"));
            } else {
                assert!(args.contains(&"--boot=12345678-1234-4234-8234-123456789abc"));
            }
        }
        let summary = report_summary(
            321,
            1000,
            "invocation",
            "run",
            ExitStatus::from_raw(0),
            false,
            &launch,
        );
        assert_eq!(summary["build_id"], "broker-B");
        assert_eq!(summary["collector_build_id"], seeddesk::build_id());
        assert_eq!(summary["build_id_status"], "observed");
        assert_eq!(summary["schema"], 1);
        assert_eq!(summary["boot_id"], launch.boot_id.as_deref().unwrap());
        assert_eq!(summary["launch_unix_seconds"], 1234567);
        let missing = LaunchEvidence {
            boot_id: None,
            ..launch
        };
        assert!(evidence_commands(
            1000,
            321,
            Path::new("/scope/session-7.scope"),
            &missing,
            true
        )
        .unwrap()
        .is_none());
    }
    #[test]
    fn per_launch_identity_follows_the_open_image_even_after_replacement_and_restoration() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("broker");
        let mut launches = Vec::new();
        for identity in ["broker-B", "broker-C", "holder-A"] {
            seeddesk_atomic_file::write(
                &path,
                seeddesk::build_identity::stamped_executable_image(identity),
            )
            .unwrap();
            let opened = File::open(&path).unwrap();
            seeddesk_atomic_file::write(
                &path,
                seeddesk::build_identity::stamped_executable_image("replacement"),
            )
            .unwrap();
            let mut launch = LaunchEvidence::capture(std::time::UNIX_EPOCH);
            (launch.broker_build_id, launch.build_id_status) =
                process_build_identity(|| Ok(false), || Ok(opened));
            assert_eq!(launch.broker_build_id, identity);
            assert_eq!(launch.build_id_status, BuildIdStatus::Observed);
            launches.push(launch);
        }
        assert_eq!(
            launches
                .iter()
                .map(|l| l.broker_build_id.as_str())
                .collect::<Vec<_>>(),
            ["broker-B", "broker-C", "holder-A"]
        );
    }

    #[test]
    fn unavailable_broker_identities_never_fall_back_to_the_collector() {
        use seeddesk::build_identity::UNIDENTIFIED_BUILD_ID;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("image");
        seeddesk_atomic_file::write(&path, b"not an ELF slot").unwrap();
        assert_eq!(
            process_build_identity(|| Ok(true), || panic!("exited child is not opened")),
            (
                UNIDENTIFIED_BUILD_ID.into(),
                BuildIdStatus::ExitedBeforeCapture
            )
        );
        let mut checks = [false, true].into_iter();
        assert_eq!(
            process_build_identity(|| Ok(checks.next().unwrap()), || File::open(&path)),
            (
                UNIDENTIFIED_BUILD_ID.into(),
                BuildIdStatus::ExitedBeforeCapture
            )
        );
        for failed_check in [0, 1] {
            let mut check = 0;
            let result = process_build_identity(
                || {
                    let index = check;
                    check += 1;
                    if index == failed_check {
                        Err(std::io::Error::other("pidfd unavailable"))
                    } else {
                        Ok(false)
                    }
                },
                || File::open(&path),
            );
            assert_eq!(
                result,
                (
                    UNIDENTIFIED_BUILD_ID.into(),
                    BuildIdStatus::ProcessImageUnreadable
                )
            );
        }
        assert_eq!(
            process_build_identity(
                || Ok(false),
                || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            ),
            (
                UNIDENTIFIED_BUILD_ID.into(),
                BuildIdStatus::ProcessImageUnreadable
            )
        );
        assert_eq!(
            process_build_identity(|| Ok(false), || File::open(&path)),
            (UNIDENTIFIED_BUILD_ID.into(), BuildIdStatus::Unstamped)
        );
        seeddesk_atomic_file::write(
            &path,
            seeddesk::build_identity::stamped_executable_image(UNIDENTIFIED_BUILD_ID),
        )
        .unwrap();
        assert_eq!(
            process_build_identity(|| Ok(false), || File::open(&path)),
            (UNIDENTIFIED_BUILD_ID.into(), BuildIdStatus::Unstamped)
        );
        seeddesk_atomic_file::write(&path, b"\x7fELFtruncated").unwrap();
        assert_eq!(
            process_build_identity(|| Ok(false), || File::open(&path)),
            (UNIDENTIFIED_BUILD_ID.into(), BuildIdStatus::MalformedStamp)
        );
    }

    #[test]
    fn report_retention_enforces_count_and_age_and_preserves_the_boundary() {
        let now = std::time::SystemTime::UNIX_EPOCH + RETENTION + Duration::from_secs(100);
        let reports = vec![
            (
                now - RETENTION - Duration::from_secs(1),
                PathBuf::from("expired"),
            ),
            (now - RETENTION, PathBuf::from("boundary")),
            (now, PathBuf::from("current")),
        ];
        assert_eq!(
            expired_reports(reports.clone(), MAX_REPORTS, now),
            [PathBuf::from("expired")]
        );
        assert_eq!(
            expired_reports(reports, 1, now),
            [PathBuf::from("expired"), PathBuf::from("boundary")]
        );
        let reports = (0..MAX_REPORTS + 1)
            .map(|i| {
                (
                    now + Duration::from_secs(i as u64),
                    PathBuf::from(format!("report-{i}")),
                )
            })
            .collect();
        assert_eq!(
            expired_reports(reports, MAX_REPORTS, now),
            [PathBuf::from("report-0")]
        );
    }

    #[test]
    fn retention_removes_only_owned_report_directories_and_never_follows_report_links() {
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
        seeddesk::runtime_installation::prepare_storage(&layout).unwrap();
        let reports = layout.resolve(locations::REPORT_DIRECTORY);
        for index in 1..=MAX_REPORTS + 1 {
            let path = reports.join(uuid::Uuid::from_u128(index as u128).to_string());
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            seeddesk_atomic_file::write(path.join("evidence"), b"evidence").unwrap();
        }
        let outside = home.path().join("outside");
        fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join("keep"), b"untouched").unwrap();
        std::os::unix::fs::symlink(
            &outside,
            reports.join(uuid::Uuid::from_u128(999).to_string()),
        )
        .unwrap();
        retain(&layout, &reports, MAX_REPORTS, WATCH.wall()).unwrap();
        assert_eq!(
            fs::read_dir(&reports)
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_type().unwrap().is_dir())
                .count(),
            MAX_REPORTS
        );
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"untouched");
    }
    #[test]
    fn system_journal_coverage_requires_the_exact_adm_membership() {
        assert!(belongs_to_adm(&["users".into(), "adm".into()]));
        for groups in [
            vec![],
            vec!["administrators".into()],
            vec!["sudo".into()],
            vec!["systemd-journal".into()],
        ] {
            assert!(!belongs_to_adm(&groups));
        }
    }
}
