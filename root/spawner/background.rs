//! Fixed holder/provisioner. It provisions when the vendor unit starts, and
//! root setup reconciles a running unit with the installed policy
//! (`reconcile`).
use super::{background_policy as rule, policy, runtime, sys, wire};
#[path = "background_holder.rs"]
mod holder;
use std::{
    fs, io,
    io::Write,
    os::{
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            fs::PermissionsExt,
            net::{SocketAddr, UnixDatagram},
        },
    },
    path::Path,
    time::Duration,
};
pub const GROUP: &str = "/sys/fs/cgroup/seeddesk-background-work.service";

pub const START_NOTICE: &str = "/var/lib/seeddesk/background-start-failed-v1";

/// Background work is useful to the desktop, but never login authority.
pub fn start_best_effort() {
    start_with_notice(start_vendor, |notice| {
        if let Err(error) = record_start_notice(Path::new(START_NOTICE), notice) {
            eprintln!("seeddesk-spawner: could not retain the background start notice: {error}");
        }
    });
}
fn start_with_notice(start: impl FnOnce() -> io::Result<()>, notice: impl FnOnce(Option<&str>)) {
    match start() {
        Ok(()) => notice(None),
        Err(error) => {
            let reason = format!(
                "SeedDesk's background jobs could not start: {error}. The desktop login continues. See journalctl -u seeddesk-background-work.service for the failure."
            );
            eprintln!(
                "seeddesk-spawner: background_holder_start_failed unit=seeddesk-background-work.service: {reason}"
            );
            notice(Some(&reason));
        }
    }
}
fn record_start_notice(path: &Path, notice: Option<&str>) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| wire::invalid("background notice has no parent"))?;
    if !policy::protected(parent)?.is_dir() {
        return Err(wire::invalid("unsafe background notice parent"));
    }
    write_start_notice(path, notice)
}
fn write_start_notice(path: &Path, notice: Option<&str>) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| wire::invalid("background notice has no parent"))?;
    match notice {
        Some(reason) => {
            use std::os::unix::fs::OpenOptionsExt;
            let temporary = path.with_extension(format!("stage-{}", std::process::id()));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            let result = (|| {
                file.write_all(reason.chars().take(240).collect::<String>().as_bytes())?;
                file.set_permissions(fs::Permissions::from_mode(0o644))?;
                file.sync_all()?;
                fs::rename(&temporary, path)?;
                fs::File::open(parent)?.sync_all()
            })();
            if result.is_err() {
                let _ = fs::remove_file(temporary);
            }
            result
        }
        None => match fs::remove_file(path) {
            Ok(()) => fs::File::open(parent)?.sync_all(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        },
    }
}
/// How many times a login asks systemd to start the holder before it reports
/// background work unavailable. systemd can refuse a start with the result
/// `resources` just after the previous login's holder stopped: systemd 259
/// failed to spawn one with EBUSY 1.1 s after the stop and started the next
/// 3 s later. Four starts stay below systemd's default limit of five starts
/// in ten seconds.
const START_ATTEMPTS: u32 = 4;
/// The pause before a refused start is repeated.
const START_PAUSE: Duration = Duration::from_millis(1500);

fn start_vendor() -> io::Result<()> {
    start_repeating(START_ATTEMPTS, start_vendor_once, |error| {
        eprintln!(
                "seeddesk-spawner: background_holder_start_refused unit=seeddesk-background-work.service: {error}; its group: {}; starting it again",
                describe_group(Path::new(GROUP))
            );
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt systemd announces nothing when it could start the refused unit
        std::thread::sleep(START_PAUSE);
    })
}

/// Start the holder, repeating a start systemd refused for want of resources
/// up to `attempts` starts in all; `refused` hears each refusal that is
/// repeated. Any other failure, and the last refusal, is the answer.
fn start_repeating(
    attempts: u32,
    mut start: impl FnMut() -> io::Result<()>,
    mut refused: impl FnMut(&io::Error),
) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match start() {
            Err(error) if error.kind() == io::ErrorKind::ResourceBusy && attempt < attempts => {
                refused(&error);
                attempt += 1;
            }
            result => return result,
        }
    }
}

/// What the background group holds, for the journal: whether it exists, and
/// for it and each child, the controllers it enables below itself, whether
/// processes remain anywhere below it and how many it holds itself.
fn describe_group(group: &Path) -> String {
    let describe = |path: &Path| {
        let read = |name: &str| {
            fs::read_to_string(path.join(name))
                .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_else(|error| format!("unreadable ({})", error.kind()))
        };
        let processes = fs::read_to_string(path.join("cgroup.procs"))
            .map(|text| text.lines().count().to_string())
            .unwrap_or_else(|error| format!("unreadable ({})", error.kind()));
        format!(
            "subtree_control=[{}] events=[{}] processes={processes}",
            read("cgroup.subtree_control"),
            read("cgroup.events"),
        )
    };
    let Ok(entries) = fs::read_dir(group) else {
        return "absent".to_owned();
    };
    let mut children = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    children.sort();
    let mut description = describe(group);
    for child in children.iter().take(8) {
        description.push_str(&format!("; {child}: {}", describe(&group.join(child))));
    }
    if children.len() > 8 {
        description.push_str(&format!("; {} more children", children.len() - 8));
    }
    description
}

fn start_vendor_once() -> io::Result<()> {
    let vendor = Path::new("/usr/lib/systemd/system/seeddesk-background-work.service");
    if !policy::protected(vendor)?.is_file()
        || fs::symlink_metadata("/run/systemd/system/seeddesk-background-work.service").is_ok()
    {
        return Err(wire::invalid("the account background unit is not ready"));
    }
    let mut command = sys::host_command("/usr/bin/systemctl");
    command.args(["start", "seeddesk-background-work.service"]);
    let mut child = command.spawn()?;
    let result = (|| {
        let handle = sys::child_pidfd(child.id() as i32)?;
        if !sys::ready_before(&handle, sys::watchdog() + Duration::from_secs(10))? {
            return Err(wire::invalid("the background unit did not become ready"));
        }
        if !child.wait()?.success() {
            if refused_for_resources() {
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    "systemd could not provide the background unit's resources",
                ));
            }
            return Err(wire::invalid("the background unit could not start"));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
/// Whether systemd ended the holder's last start with the result
/// `resources`: it could not spawn it at all, so no holder ran.
fn refused_for_resources() -> bool {
    sys::host_command("/usr/bin/systemctl")
        .args([
            "show",
            "--property=Result",
            "--value",
            "seeddesk-background-work.service",
        ])
        .output()
        .is_ok_and(|output| output.status.success() && output.stdout.trim_ascii() == b"resources")
}
fn require_empty_parent(group: &Path) -> io::Result<()> {
    if fs::read_to_string(group.join("cgroup.procs"))?
        .split_whitespace()
        .next()
        .is_some()
    {
        return Err(io::Error::other("background parent contains processes"));
    }
    Ok(())
}

pub fn run() -> io::Result<()> {
    runtime::require_unit("/seeddesk-background-work.service/work")?;
    let account = policy::Account::configured()?;
    let group = Path::new(GROUP);
    // systemd's DelegateSubgroup leaves this parent empty. Delegate=cpuset
    // ensures its cpuset files exist without an account manager operation.
    policy::protected(group)?;
    require_empty_parent(group)?;
    let cpus = rule::background_cpu_partition()?.background_cpu_list();
    let high = rule::background_work_memory_high()?;
    run_with(
        || provision(group, account.uid, &cpus, high),
        notification_socket,
        holder::run,
    )
}

fn run_with(
    provision: impl FnOnce() -> io::Result<()>,
    connect: impl FnOnce() -> io::Result<UnixDatagram>,
    hold: impl FnOnce(UnixDatagram) -> io::Result<()>,
) -> io::Result<()> {
    provision()?;
    // Connect while setup authority still exists. The holder never opens a
    // socket or chooses a destination once its permanent boundary is active.
    hold(connect()?)
}

fn provision(group: &Path, uid: u32, cpus: &str, high: u64) -> io::Result<()> {
    // The freshly starting fixed unit calls this; root setup reconciles a
    // unit that is already running through `reconcile` instead.
    provision_with(group, uid, cpus, high, set_unit_properties)
}

fn set_unit_properties(arguments: &[String]) -> io::Result<()> {
    let status = sys::host_command("/usr/bin/systemctl")
        .args(arguments)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(
            "systemd refused the background unit's limits",
        ))
    }
}

/// The spawner mode root setup runs after installing a package.
pub const RECONCILE_ARGUMENT: &str = "--reconcile-background-work";

/// Bring a running background unit to this package's policy: its CPU
/// partition and memory ceiling, its children's controllers and the `work`
/// leaf's CPU weight. The unit provisions only when it starts, and it keeps
/// running across installations, so without this a new policy waited for
/// the next reboot. Each value is read back from the live cgroup, and what
/// changed is said on standard output. A unit that is not running takes the
/// policy when it next starts.
pub fn reconcile() -> io::Result<()> {
    if sys::euid() != 0 {
        return Err(wire::invalid("reconciling background work requires root"));
    }
    let group = Path::new(GROUP);
    if fs::symlink_metadata(group).is_err() {
        println!(
            "SeedDesk's background work is not running; it takes this package's limits when it next starts."
        );
        return Ok(());
    }
    policy::protected(group)?;
    let account = policy::Account::configured()?;
    let cpus = rule::background_cpu_partition()?.background_cpu_list();
    let high = rule::background_work_memory_high()?;
    for line in reconcile_with(group, account.uid, &cpus, high, set_unit_properties)? {
        println!("{line}");
    }
    Ok(())
}

/// What a running background group holds of the policy.
#[derive(Debug, PartialEq, Eq)]
struct Live {
    cpus: String,
    high: String,
    leaf_weight: Option<String>,
    children: String,
}

impl Live {
    fn read(group: &Path) -> io::Result<Self> {
        let read =
            |name: &str| fs::read_to_string(group.join(name)).map(|text| text.trim().to_owned());
        Ok(Self {
            cpus: read("cpuset.cpus")?,
            high: read("memory.high")?,
            leaf_weight: read("work/cpu.weight").ok(),
            children: read("cgroup.subtree_control")?,
        })
    }
}

fn reconcile_with(
    group: &Path,
    uid: u32,
    cpus: &str,
    high: u64,
    set: impl FnOnce(&[String]) -> io::Result<()>,
) -> io::Result<Vec<String>> {
    require_empty_parent(group)?;
    let before = Live::read(group)?;
    let limits_match = rule::parse_cpu_list(&before.cpus)? == rule::parse_cpu_list(cpus)?
        && before.high == high.to_string();
    // Unchanged limits send systemd nothing; changed ones replace the unit's
    // runtime properties, which it applies to the live group at once.
    provision_with(group, uid, cpus, high, |arguments| {
        if limits_match {
            Ok(())
        } else {
            set(arguments)
        }
    })?;
    let after = Live::read(group)?;
    let mut lines = Vec::new();
    let mut said = |what: &str, was: &str, now: &str| {
        lines.push(if was == now {
            format!("Background work's {what} already matched: {now}.")
        } else {
            format!("Background work's {what} is now {now} (it was {was}).")
        });
    };
    said("CPUs", &before.cpus, &after.cpus);
    said("memory ceiling", &before.high, &after.high);
    said("children's controllers", &before.children, &after.children);
    if let Some(now) = &after.leaf_weight {
        said(
            "work leaf CPU weight",
            before.leaf_weight.as_deref().unwrap_or("unset"),
            now,
        );
    }
    lines.push(
        "The running background unit holds these now; no reboot or restart is needed for them."
            .to_owned(),
    );
    Ok(lines)
}
fn provision_with(
    group: &Path,
    uid: u32,
    cpus: &str,
    high: u64,
    set: impl FnOnce(&[String]) -> io::Result<()>,
) -> io::Result<()> {
    set_limits_with(cpus, high, set)?;
    if rule::parse_cpu_list(&fs::read_to_string(group.join("cpuset.cpus"))?)?
        != rule::parse_cpu_list(cpus)?
        || fs::read_to_string(group.join("memory.high"))?.trim() != high.to_string()
    {
        return Err(io::Error::other("background limits did not take effect"));
    }
    rule::delegate_background_work_group(group, uid)?;
    rule::weigh_background_work_leaf(group)
}

fn set_limits_with(
    cpus: &str,
    high: u64,
    set: impl FnOnce(&[String]) -> io::Result<()>,
) -> io::Result<()> {
    let parsed = rule::parse_cpu_list(cpus)?;
    if parsed.is_empty() || high == 0 {
        return Err(io::Error::other("empty background limits"));
    }
    // Persist the exact properties in systemd's runtime drop-ins. A later
    // realisation or daemon-reload reapplies these, rather than default limits.
    set(&[
        "set-property".into(),
        "--runtime".into(),
        "seeddesk-background-work.service".into(),
        format!("AllowedCPUs={cpus}"),
        format!("MemoryHigh={high}"),
    ])
}

pub(super) fn ready() -> io::Result<()> {
    notification_socket()?.send(b"READY=1")?;
    Ok(())
}
fn notification_socket() -> io::Result<UnixDatagram> {
    let name = std::env::var_os("NOTIFY_SOCKET")
        .ok_or_else(|| io::Error::other("background holder has no systemd readiness endpoint"))?;
    let bytes = name.as_bytes();
    let address = if let Some(abstract_name) = bytes.strip_prefix(b"@") {
        SocketAddr::from_abstract_name(abstract_name)?
    } else {
        SocketAddr::from_pathname(Path::new(&name))?
    };
    connect_notification(&address)
}
fn connect_notification(address: &SocketAddr) -> io::Result<UnixDatagram> {
    let socket = UnixDatagram::unbound()?;
    socket.connect_addr(address)?;
    Ok(socket)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, name: &str, body: &str) {
        seeddesk_root_atomic_file::write(root.join(name), body).unwrap();
    }

    fn seed_cgroup(cpus: &str, memory_high: &str, work_weight: Option<&str>) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("cpuset.cpus", cpus),
            ("memory.high", memory_high),
            ("cgroup.procs", ""),
            ("cgroup.controllers", "memory cpu"),
            ("cgroup.subtree_control", "memory cpu"),
        ] {
            put(root.path(), name, body);
        }
        if let Some(weight) = work_weight {
            fs::create_dir(root.path().join("work")).unwrap();
            put(root.path(), "work/cpu.weight", weight);
        }
        root
    }
    #[test]
    fn a_start_refused_for_resources_is_repeated_up_to_the_attempt_limit_and_nothing_else_is() {
        let busy = || io::Error::new(io::ErrorKind::ResourceBusy, "busy");
        let mut starts = 0;
        let mut refusals = 0;
        start_repeating(
            4,
            || {
                starts += 1;
                if starts < 3 {
                    Err(busy())
                } else {
                    Ok(())
                }
            },
            |_| refusals += 1,
        )
        .unwrap();
        assert_eq!((starts, refusals), (3, 2));

        let mut starts = 0;
        let error = start_repeating(
            4,
            || {
                starts += 1;
                Err(busy())
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(
            starts, 4,
            "the start limit allows five starts in ten seconds"
        );

        let mut starts = 0;
        let error = start_repeating(
            4,
            || {
                starts += 1;
                Err(wire::invalid("the background unit could not start"))
            },
            |_| panic!("an ordinary failure is not a refusal"),
        )
        .unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(starts, 1);
    }
    #[test]
    fn the_group_description_names_each_child_s_controllers_and_processes() {
        let root = tempfile::tempdir().unwrap();
        let group = root.path().join("seeddesk-background-work.service");
        assert_eq!(describe_group(&group), "absent");
        fs::create_dir_all(group.join("work")).unwrap();
        for (name, body) in [
            ("cgroup.subtree_control", "cpu memory\n"),
            ("cgroup.events", "populated 1\nfrozen 0\n"),
            ("cgroup.procs", ""),
            ("work/cgroup.subtree_control", "memory\n"),
            ("work/cgroup.procs", "12\n13\n"),
        ] {
            put(&group, name, body);
        }
        let description = describe_group(&group);
        assert!(
            description.starts_with(
                "subtree_control=[cpu memory] events=[populated 1 frozen 0] processes=0; work: subtree_control=[memory] events=[unreadable"
            ),
            "{description}"
        );
        assert!(description.ends_with("processes=2"), "{description}");
    }
    #[test]
    fn the_background_failure_notice_is_atomic_public_read_only_and_cleared_on_success() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("background-notice");
        write_start_notice(&path, Some("first failure")).unwrap();
        let first = fs::File::open(&path).unwrap();
        write_start_notice(&path, Some("second failure")).unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_ne!(
            first.metadata().unwrap().ino(),
            fs::metadata(&path).unwrap().ino()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "second failure");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        write_start_notice(&path, None).unwrap();
        assert!(!path.exists());
    }
    #[test]
    fn legacy_jobs_in_children_do_not_refuse_the_vendor_holder_and_parent_failures_are_not_login_failures(
    ) {
        let group = tempfile::tempdir().unwrap();
        seeddesk_root_atomic_file::write(group.path().join("cgroup.procs"), "").unwrap();
        fs::create_dir(group.path().join("work")).unwrap();
        seeddesk_root_atomic_file::write(group.path().join("work/cgroup.procs"), "123\n456\n")
            .unwrap();
        require_empty_parent(group.path()).unwrap();
        // A surviving older layout's direct members really would refuse the
        // vendor holder. They never turn that refusal into a login rollback.
        seeddesk_root_atomic_file::write(group.path().join("cgroup.procs"), "123\n").unwrap();
        let mut seen = String::new();
        start_with_notice(
            || require_empty_parent(group.path()),
            |notice| seen = notice.unwrap().to_owned(),
        );
        assert!(seen.contains("background parent contains processes"));
        assert!(seen.contains("desktop login continues"));
        assert_eq!(
            fs::read_to_string(group.path().join("work/cgroup.procs")).unwrap(),
            "123\n456\n"
        );
        start_with_notice(|| Ok(()), |notice| assert!(notice.is_none()));
    }
    #[test]
    fn provision_sets_the_common_parent_limits_and_existing_child_controllers() {
        let root = seed_cgroup("0-7", "max", None);
        let uid = sys::euid();
        provision_with(root.path(), uid, "2-3,6-7", 1_535_115_264, |arguments| {
            assert_eq!(
                arguments,
                [
                    "set-property",
                    "--runtime",
                    "seeddesk-background-work.service",
                    "AllowedCPUs=2-3,6-7",
                    "MemoryHigh=1535115264"
                ]
            );
            // Model systemd applying and retaining its unit properties. The
            // fixture has no host manager and never sends it a real command.
            seeddesk_root_atomic_file::write(root.path().join("cpuset.cpus"), "2-3,6-7")?;
            seeddesk_root_atomic_file::write(root.path().join("memory.high"), "1535115264")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("cpuset.cpus")).unwrap(),
            "2-3,6-7"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("memory.high")).unwrap(),
            "1535115264"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("cgroup.subtree_control")).unwrap(),
            "memory cpu"
        );
    }
    #[test]
    fn provision_weighs_the_work_leaf_between_a_job_and_a_guest() {
        let root = seed_cgroup("2-3", "1024", Some("100"));
        provision_with(root.path(), sys::euid(), "2-3", 1024, |_| Ok(())).unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("work/cpu.weight")).unwrap(),
            rule::BACKGROUND_WORK_LEAF_CPU_WEIGHT.to_string()
        );
        const {
            assert!(
                rule::BACKGROUND_WORK_LEAF_CPU_WEIGHT > 100
                    && rule::BACKGROUND_WORK_LEAF_CPU_WEIGHT < 1000,
                "agents and gate drivers outweigh a compilation and stay below a VM guest"
            );
        }
    }
    #[test]
    fn reconciling_a_running_unit_applies_only_what_differs_and_reads_it_back() {
        let root = seed_cgroup("0-7", "max", Some("100"));
        let sent = std::cell::Cell::new(0);
        let lines = reconcile_with(root.path(), sys::euid(), "2-3", 1024, |_| {
            sent.set(sent.get() + 1);
            seeddesk_root_atomic_file::write(root.path().join("cpuset.cpus"), "2-3")?;
            seeddesk_root_atomic_file::write(root.path().join("memory.high"), "1024")
        })
        .unwrap();
        assert_eq!(sent.get(), 1);
        let weight = rule::BACKGROUND_WORK_LEAF_CPU_WEIGHT;
        assert_eq!(
            lines,
            [
                "Background work's CPUs is now 2-3 (it was 0-7).".to_owned(),
                "Background work's memory ceiling is now 1024 (it was max).".to_owned(),
                "Background work's children's controllers already matched: memory cpu.".to_owned(),
                format!("Background work's work leaf CPU weight is now {weight} (it was 100)."),
                "The running background unit holds these now; no reboot or restart is needed for them."
                    .to_owned(),
            ]
        );
        // Again: everything matches, and systemd is sent nothing.
        let again = reconcile_with(root.path(), sys::euid(), "2-3", 1024, |_| {
            panic!("matching limits were sent to systemd")
        })
        .unwrap();
        assert!(
            again[..4]
                .iter()
                .all(|line| line.contains("already matched")),
            "{again:?}"
        );
    }
    #[test]
    fn reconciling_refuses_a_parent_holding_processes() {
        let root = tempfile::tempdir().unwrap();
        seeddesk_root_atomic_file::write(root.path().join("cgroup.procs"), "4242\n").unwrap();
        let error = reconcile_with(root.path(), 1000, "2-3", 1024, |_| {
            panic!("an occupied parent reached systemd")
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "background parent contains processes");
    }
    #[test]
    fn refused_unit_properties_do_not_delegate_or_announce_readiness() {
        let root = tempfile::tempdir().unwrap();
        let error = provision_with(root.path(), 1000, "2-3", 1024, |_| {
            Err(io::Error::other("manager refused"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "manager refused");
        assert!(!root.path().join("cgroup.subtree_control").exists());
        for (cpus, high) in [("", 1024), ("2-3", 0), ("garbage", 1024)] {
            assert!(
                set_limits_with(cpus, high, |_| panic!("invalid limits reached systemd")).is_err()
            );
        }
    }
    #[test]
    fn holder_publishes_the_systemd_readiness_datagram() {
        let root = tempfile::tempdir().unwrap();
        let address = SocketAddr::from_pathname(root.path().join("notify")).unwrap();
        let listener = UnixDatagram::bind_addr(&address).unwrap();
        connect_notification(&address)
            .unwrap()
            .send(b"READY=1")
            .unwrap();
        let mut body = [0u8; 32];
        let size = listener.recv(&mut body).unwrap();
        assert_eq!(&body[..size], b"READY=1");
    }
    #[test]
    fn failed_provisioning_or_notify_connection_never_enters_the_holder() {
        let error = run_with(
            || Err(io::Error::other("provisioning refused")),
            || panic!("failed provisioning reached notify setup"),
            |_| panic!("failed provisioning reached the holder"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "provisioning refused");
        let provisioned = std::cell::Cell::new(false);
        let error = run_with(
            || {
                provisioned.set(true);
                Ok(())
            },
            || {
                assert!(provisioned.get());
                Err(io::Error::other("no notify endpoint"))
            },
            |_| panic!("failed connection reached the holder"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "no notify endpoint");
    }
    #[test]
    fn readback_or_delegation_failure_never_reaches_the_holder_transition() {
        for failure in ["cpuset.cpus", "memory.high", "cgroup.subtree_control"] {
            let root = tempfile::tempdir().unwrap();
            for (name, value) in [("cpuset.cpus", "2-3"), ("memory.high", "1024")] {
                seeddesk_root_atomic_file::write(root.path().join(name), value).unwrap();
            }
            if failure != "cgroup.subtree_control" {
                seeddesk_root_atomic_file::write(root.path().join(failure), "0").unwrap();
            }
            assert!(run_with(
                || provision_with(root.path(), sys::euid(), "2-3", 1024, |_| Ok(())),
                || panic!("failed readback/delegation reached notify setup"),
                |_| panic!("failed readback/delegation reached holder confinement"),
            )
            .is_err());
        }
    }
    #[test]
    fn the_notify_connection_pins_the_destination_before_holder_confinement() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("notify");
        let address = SocketAddr::from_pathname(&path).unwrap();
        let original = UnixDatagram::bind_addr(&address).unwrap();
        let socket = connect_notification(&address).unwrap();
        fs::remove_file(&path).unwrap();
        let replacement = UnixDatagram::bind_addr(&address).unwrap();
        socket.send(b"READY=1").unwrap();
        for listener in [&original, &replacement] {
            listener.set_nonblocking(true).unwrap();
        }
        let mut body = [0; 32];
        let n = original.recv(&mut body).unwrap();
        assert_eq!(&body[..n], b"READY=1");
        assert_eq!(
            replacement.recv(&mut body).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let abstract_address =
            SocketAddr::from_abstract_name(root.path().as_os_str().as_bytes()).unwrap();
        let abstract_listener = UnixDatagram::bind_addr(&abstract_address).unwrap();
        connect_notification(&abstract_address)
            .unwrap()
            .send(b"READY=1")
            .unwrap();
        abstract_listener.set_nonblocking(true).unwrap();
        let n = abstract_listener.recv(&mut body).unwrap();
        assert_eq!(&body[..n], b"READY=1");
    }
}
