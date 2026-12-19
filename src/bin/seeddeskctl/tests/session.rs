use crate::session::cleanup::{
    only_retiring_login_session_remains, recorded_login_session_scope,
    wait_for_target_vt_available_with, wait_for_target_vt_available_with_clock,
    TARGET_VT_COLLISION,
};
use crate::session::service::write_automatic_report_completion;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn automatic_report_completion_carries_the_original_hook_identity() {
    #[cfg(feature = "harness-clock")]
    let directory = tempfile::tempdir().unwrap();
    #[cfg(feature = "harness-clock")]
    seeddesk::clock::harness::HarnessClock::install(directory.path()).measure_real_time();
    let run = "11111111-2222-4333-8444-555555555555";
    let invocation = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut output = Vec::new();
    let before = seeddesk::clock::measurement_monotonic().as_micros();
    write_automatic_report_completion(run, Some(invocation), &mut output);
    let after = seeddesk::clock::measurement_monotonic().as_micros();
    let record: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(record.as_object().unwrap().len(), 7);
    assert_eq!(record["event"], "automatic_crash_report_completed");
    assert_eq!(record["invocation"], invocation);
    assert_eq!(record["run"], run);
    assert_eq!(record["pid"], std::process::id());
    assert_eq!(
        record["start_ticks"],
        crate::session::retirement::process_birth(std::process::id() as i32)
            .unwrap()
            .unwrap()
    );
    assert_eq!(
        record["boot"],
        uuid::Uuid::parse_str(
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .unwrap()
                .trim()
        )
        .unwrap()
        .simple()
        .to_string()
    );
    assert!((before..=after).contains(&u128::from(record["monotonic_us"].as_u64().unwrap())));
    assert_eq!(output.iter().filter(|byte| **byte == b'\n').count(), 1);
    assert!(output.len() < 1024);
}

#[test]
fn automatic_report_completion_is_best_effort_and_never_invents_an_identity() {
    struct RefusingWriter;
    impl std::io::Write for RefusingWriter {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("diagnostic destination unavailable"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let run = "11111111-2222-4333-8444-555555555555";
    for invocation in [
        None,
        Some(""),
        Some("invalid"),
        Some("00000000000000000000000000000000"),
    ] {
        let mut output = Vec::new();
        write_automatic_report_completion(run, invocation, &mut output);
        assert!(output.is_empty());
    }
    write_automatic_report_completion(
        run,
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        &mut RefusingWriter,
    );
}

#[test]
fn only_a_session_control_group_is_one_the_exit_hook_ends() {
    assert_eq!(
        recorded_login_session_scope("/sys/fs/cgroup/user.slice/user-1000.slice/session-3.scope\n"),
        Some(PathBuf::from(
            "/sys/fs/cgroup/user.slice/user-1000.slice/session-3.scope"
        ))
    );
    for refused in [
        "",
        "\n",
        "/sys/fs/cgroup",
        "/sys/fs/cgroup/",
        "/sys/fs/cgroup/system.slice/seeddesk.service",
        "/sys/fs/cgroup/user.slice/session-.scope",
        "/sys/fs/cgroup/user.slice/session-3 4.scope",
        "/sys/fs/cgroup/../../etc/session-3.scope",
        "/etc/session-3.scope",
        "session-3.scope",
    ] {
        assert_eq!(
            recorded_login_session_scope(refused),
            None,
            "acted on {refused:?}"
        );
    }
}

#[test]
fn cleanup_waits_only_for_its_processless_retiring_login_session() {
    let retiring = BTreeSet::from(["c3".to_owned()]);
    let no_processes = BTreeSet::new();
    assert!(only_retiring_login_session_remains(
        &retiring,
        &no_processes,
        Some("c3"),
    ));

    for sessions in [
        BTreeSet::new(),
        BTreeSet::from(["c4".to_owned()]),
        BTreeSet::from(["c3".to_owned(), "c4".to_owned()]),
    ] {
        assert!(!only_retiring_login_session_remains(
            &sessions,
            &no_processes,
            Some("c3"),
        ));
    }
    assert!(!only_retiring_login_session_remains(
        &retiring,
        &BTreeSet::from([2146]),
        Some("c3"),
    ));
    assert!(!only_retiring_login_session_remains(
        &retiring,
        &no_processes,
        None,
    ));
}

#[test]
fn reopening_pam_waits_for_both_the_closed_login_and_its_vt_descriptors() {
    let start = TARGET_VT_COLLISION.now();
    let clock = std::cell::Cell::new(start);
    let old_login = BTreeSet::from(["c3".to_owned()]);
    let old_processes = BTreeSet::from([2146]);
    let mut observations = [
        (old_login.clone(), old_processes.clone()),
        (old_login, BTreeSet::new()),
        (BTreeSet::new(), old_processes),
        (BTreeSet::new(), BTreeSet::new()),
    ]
    .into_iter();
    let mut pauses = Vec::new();
    wait_for_target_vt_available_with_clock(
        start + Duration::from_secs(20),
        || Ok(observations.next().expect("one observation per attempt")),
        |duration| {
            pauses.push(duration);
            clock.set(clock.get() + duration);
        },
        || clock.get(),
    )
    .unwrap();
    assert_eq!(pauses, [Duration::from_millis(25); 3]);
    assert!(observations.next().is_none());

    let failure = wait_for_target_vt_available_with_clock(
        start,
        || anyhow::bail!("logind cannot answer"),
        |_| panic!("a failed observation cannot authorize reopening PAM"),
        || start,
    )
    .unwrap_err();
    assert!(failure.to_string().contains("logind cannot answer"));
    let occupied = wait_for_target_vt_available_with_clock(
        start,
        || Ok((BTreeSet::from(["c4".to_owned()]), BTreeSet::from([9000]))),
        |_| panic!("an exhausted wait must preserve the foreign VT owner"),
        || start,
    )
    .unwrap_err();
    assert!(occupied.to_string().contains("9000"));
}

#[test]
fn target_vt_rechecks_a_transient_owner_without_terminating_it() {
    let occupied = (BTreeSet::new(), BTreeSet::from([2146]));
    let available = (BTreeSet::new(), BTreeSet::new());
    let mut observations = [occupied, available].into_iter();
    let mut pauses = Vec::new();

    wait_for_target_vt_available_with(
        TARGET_VT_COLLISION.deadline(Duration::from_secs(1)),
        || Ok(observations.next().expect("one observation per attempt")),
        |duration| pauses.push(duration),
    )
    .unwrap();

    assert_eq!(pauses.len(), 1);
}

#[test]
fn target_vt_preserves_and_refuses_an_owner_which_outlasts_the_grace() {
    let error = wait_for_target_vt_available_with(
        TARGET_VT_COLLISION.now(),
        || Ok((BTreeSet::new(), BTreeSet::from([2146]))),
        |_| panic!("an expired grace must not sleep"),
    )
    .unwrap_err();

    let message = format!("{error:#}");
    assert!(message.contains("target VT9 is occupied"));
    assert!(message.contains("2146"));
}
