use crate::session::retirement::{
    await_drained, population_read, process_birth, publish, InstalledIdentity, PinnedGroup,
    Population, RetirementReceipt,
};
use anyhow::{bail, Result};
use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{self, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use uuid::Uuid;

#[test]
fn original_creators_close_before_the_fresh_login_scope_observation() {
    let trace = RefCell::new(Vec::new());
    let mut births = [false, true, true, true].into_iter();
    let mut services = [Population::Populated, Population::Empty, Population::Empty].into_iter();
    let mut logins = [Population::Populated, Population::Empty].into_iter();
    let result = await_drained(
        || {
            trace.borrow_mut().push("birth");
            Ok(births.next().unwrap())
        },
        || {
            trace.borrow_mut().push("service");
            Ok(services.next().unwrap())
        },
        || {
            trace.borrow_mut().push("login");
            Ok(logins.next().unwrap())
        },
        || Ok(()),
        || trace.borrow_mut().push("pause"),
    )
    .unwrap();
    assert_eq!(result, (Population::Empty, Population::Empty));
    assert_eq!(
        *trace.borrow(),
        [
            "birth", "pause", "birth", "service", "pause", "birth", "service", "login", "pause",
            "birth", "service", "login"
        ]
    );
}

#[test]
fn retained_service_and_login_descriptors_ignore_recreated_pathnames() {
    let root = tempfile::tempdir().unwrap();
    for name in ["original-service", "original-login"] {
        fs::create_dir(root.path().join(name)).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
        fs::write(
            root.path().join(name).join("cgroup.events"),
            "populated 1\nfrozen 0\n",
        )
        .unwrap();
    }
    let directory = File::open(root.path()).unwrap();
    let mut service =
        PinnedGroup::pin(&directory, std::path::Path::new("original-service")).unwrap();
    let mut login = PinnedGroup::pin(&directory, std::path::Path::new("original-login")).unwrap();
    let retained = (service.identities().unwrap(), login.identities().unwrap());
    for name in ["original-service", "original-login"] {
        fs::rename(
            root.path().join(name),
            root.path().join(format!("held-{name}")),
        )
        .unwrap();
        fs::create_dir(root.path().join(name)).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
        fs::write(
            root.path().join(name).join("cgroup.events"),
            "populated 0\n",
        )
        .unwrap();
    }
    assert_eq!(service.population().unwrap(), Population::Populated);
    assert_eq!(login.population().unwrap(), Population::Populated);
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
    fs::write(
        root.path().join("held-original-service/cgroup.events"),
        "populated 0\n",
    )
    .unwrap();
    assert_eq!(service.population().unwrap(), Population::Empty);
    assert_eq!(login.population().unwrap(), Population::Populated);
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
    fs::write(
        root.path().join("held-original-login/cgroup.events"),
        "populated 0\n",
    )
    .unwrap();
    assert_eq!(login.population().unwrap(), Population::Empty);
    assert_eq!(
        (service.identities().unwrap(), login.identities().unwrap()),
        retained
    );
    for path in ["../original-login", "/original-login", ""] {
        assert!(PinnedGroup::pin(&directory, std::path::Path::new(path)).is_err());
    }
}

#[test]
fn only_removed_pinned_events_are_absence_and_unknown_observations_fail() {
    assert_eq!(
        population_read(Err(io::Error::from_raw_os_error(libc::ENODEV).into())).unwrap(),
        Population::Removed
    );
    for number in [libc::EACCES, libc::EIO, libc::ENOENT, libc::ESRCH] {
        assert!(population_read(Err(io::Error::from_raw_os_error(number).into())).is_err());
    }
    for text in [
        "",
        "frozen 0\n",
        "populated 2\n",
        "populated 0\npopulated 1\n",
        "populated\n",
    ] {
        assert!(population_read(Ok(text.as_bytes().to_vec())).is_err());
    }
    let result = await_drained(
        || Ok(true),
        || bail!("unreadable original service"),
        || panic!("unknown creator group cannot reach login observation"),
        || Ok(()),
        || {},
    );
    assert!(result.is_err());
    let result = await_drained(
        || panic!("expired guard cannot read custody"),
        || Ok(Population::Empty),
        || Ok(Population::Empty),
        || bail!("expired"),
        || {},
    );
    assert!(result.is_err());
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn an_exited_original_creator_stays_present_until_its_parent_reaps_it() {
    let mut child = OwnedChild(
        Command::new("/bin/sh")
            .args(["-c", "read -r line; exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let pid = i32::try_from(child.0.id()).unwrap();
    let birth = process_birth(pid).unwrap().unwrap();
    child
        .0
        .stdin
        .take()
        .unwrap()
        .write_all(b"release\n")
        .unwrap();
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
    loop {
        // WNOWAIT deliberately keeps the original task for the strict check.
        // SAFETY: this is our unreaped child and one writable siginfo value.
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let status = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as u32,
                &raw mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        };
        assert_eq!(status, 0);
        if unsafe { info.si_pid() } == pid {
            break;
        }
        assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
        std::thread::yield_now();
    }
    assert_eq!(process_birth(pid).unwrap(), Some(birth));
    assert!(child.0.wait().unwrap().success());
    assert_eq!(process_birth(pid).unwrap(), None);
}

fn receipt() -> RetirementReceipt {
    RetirementReceipt {
        schema: 1,
        receipt: Uuid::new_v4().to_string(),
        installed: InstalledIdentity {
            boot: Uuid::new_v4().simple().to_string(),
            invocation: Uuid::new_v4().simple().to_string(),
            run: Uuid::new_v4().to_string(),
            pid: 42,
            started: 11,
            start_ticks: 12,
        },
        service_group: [1, 2],
        service_events: [1, 3],
        group: [1, 4],
        events: [1, 5],
        creator_reaped: true,
        service_state: Population::Empty,
        scope_state: Population::Removed,
    }
}

#[test]
fn completed_receipt_is_atomic_bounded_and_outside_the_replaced_runtime_directory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("retirement.json");
    let old = receipt();
    publish(&old, &path)?;
    let mut original = File::open(&path)?;
    let new = receipt();
    publish(&new, &path)?;
    let held: serde_json::Value = serde_json::from_reader(&mut original)?;
    let current: serde_json::Value = serde_json::from_reader(File::open(&path)?)?;
    assert_eq!(held["receipt"], old.receipt);
    assert_eq!(current["receipt"], new.receipt);
    assert!(fs::metadata(path)?.len() < 4096);
    assert_eq!(fs::read_dir(root.path())?.count(), 1);
    Ok(())
}
