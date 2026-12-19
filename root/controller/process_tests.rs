use super::*;
use std::{fs::File, os::fd::AsRawFd};

#[test]
fn host_children_close_unrelated_inherited_descriptors() {
    let file = File::open("/dev/null").unwrap();
    let fd = file.as_raw_fd();
    rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).unwrap();
    let result = output(
        Command::new("/bin/sh").args(["-c", &format!("test ! -e /proc/self/fd/{fd}")]),
        "descriptor probe",
    )
    .unwrap();
    assert!(result.status.success());
}

#[test]
fn exec_failure_keeps_its_error_pipe_until_exec() {
    let error = output(
        &mut Command::new("/missing-seeddesk-exec-fixture"),
        "exec probe",
    )
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn account_children_clear_every_capability_set_before_exec() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "while read name value rest; do case $name in CapInh:|CapPrm:|CapEff:|CapAmb:) test \"$value\" = 0000000000000000 || exit 1;; esac; done < /proc/self/status"]);
    unsafe {
        command.pre_exec(clear_capabilities);
    }
    assert!(command.status().unwrap().success());
}

#[test]
fn console_stop_waits_for_real_completion_and_refuses_unanswered_expiry() {
    let pauses = std::cell::Cell::new(0);
    let mut observations = ["active", "deactivating", "inactive"].into_iter();
    wait_for_stopped(
        "fixture.service",
        || Ok(observations.next().unwrap().to_owned()),
        || false,
        || pauses.set(pauses.get() + 1),
    )
    .unwrap();
    assert_eq!(pauses.get(), 2);
    let error = wait_for_stopped(
        "fixture.service",
        || anyhow::bail!("host unavailable"),
        || true,
        || panic!("expiry must not pause"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("fixture.service=unanswered"));
    wait_for_stopped(
        "fixture.service",
        || Ok("failed".to_owned()),
        || true,
        || panic!("finished state must not pause"),
    )
    .unwrap();
}

#[test]
fn console_opener_exits_naturally_or_is_stopped_only_after_its_bound() {
    let pauses = std::cell::Cell::new(0);
    let mut observations = ["active", "deactivating", "inactive"].into_iter();
    finish_console_stop(
        "fixture.service",
        || Ok(observations.next().unwrap().to_owned()),
        || false,
        || false,
        || panic!("the opener that exits naturally must not be stopped"),
        || pauses.set(pauses.get() + 1),
    )
    .unwrap();
    assert_eq!(pauses.get(), 2);

    pauses.set(0);
    let stopped = std::cell::Cell::new(false);
    let mut observations = ["active", "active", "active", "deactivating", "inactive"].into_iter();
    finish_console_stop(
        "fixture.service",
        || Ok(observations.next().unwrap().to_owned()),
        || pauses.get() >= 2,
        || false,
        || {
            assert_eq!(pauses.get(), 2, "orphan stop must wait for the bound");
            stopped.set(true);
            Ok(())
        },
        || pauses.set(pauses.get() + 1),
    )
    .unwrap();
    assert!(stopped.get());
    assert_eq!(pauses.get(), 3);
}
