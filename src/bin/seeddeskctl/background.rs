use anyhow::{Context, Result};
use seeddesk::resource_control::{
    background_work_control_group, background_work_is_available, enter_background_work,
    BACKGROUND_WORK_SOCKET_ENV,
};
use std::{ffi::OsString, os::unix::process::CommandExt, process::Command, time::Duration};

// Let the fixed service's two-second restart backoff finish, with a short
// startup margin. Healthy enrollment never waits; failed enrollment retries once.
const ENROLLMENT_RETRY_DELAY: Duration = Duration::from_millis(2250);

/// Self-enroll through the privileged service before creating any
/// of the requested process tree.
pub(crate) fn run_background(command: Vec<OsString>) -> Result<()> {
    let mut arguments = command.into_iter();
    let program = arguments
        .next()
        .context("run-background requires a program")?;
    let mut command = Command::new(&program);
    let available = background_work_is_available()?;
    // Check /proc/self/cgroup rather than env; re-enrolling a scheduled child drops its cgroup
    // limits.
    let already_enrolled = available
        && in_background_tree(
            &std::fs::read_to_string("/proc/self/cgroup")?,
            background_work_control_group().strip_prefix("/sys/fs/cgroup")?,
        )?;
    let enrollment = if already_enrolled {
        Some(Ok(()))
    } else {
        enroll_with_retry(available, enter_background_work, |delay| {
            // sleep: exempt the enrollment protocol reports refusal without a
            // readiness event; wait one restart backoff before the only retry.
            #[allow(clippy::disallowed_methods)]
            std::thread::sleep(delay);
        })
    };
    configure_enrollment(&mut command, enrollment)?;
    // Clear socket env so nested commands inside the cgroup do not re-enroll.
    std::env::remove_var(BACKGROUND_WORK_SOCKET_ENV);
    let error = command.args(arguments).exec();
    Err(error).with_context(|| format!("execute background program {program:?}"))
}

fn in_background_tree(cgroups: &str, root: &std::path::Path) -> Result<bool> {
    let mut unified = cgroups.lines().filter_map(|line| line.strip_prefix("0::"));
    let group = unified
        .next()
        .context("the process has no unified kernel cgroup membership")?;
    anyhow::ensure!(
        unified.next().is_none(),
        "the process has ambiguous unified kernel cgroup membership"
    );
    let actual = std::path::Path::new(group);
    anyhow::ensure!(
        actual.is_absolute()
            && !actual
                .components()
                .any(|component| component == std::path::Component::ParentDir),
        "the process has invalid kernel cgroup membership"
    );
    let root = std::path::Path::new("/").join(root);
    Ok(actual.starts_with(root))
}

fn enroll_with_retry(
    available: bool,
    mut enroll: impl FnMut() -> Result<()>,
    wait: impl FnOnce(Duration),
) -> Option<Result<()>> {
    available.then(|| match enroll() {
        Ok(()) => Ok(()),
        Err(first) => {
            wait(ENROLLMENT_RETRY_DELAY);
            enroll()
                .with_context(|| format!("background enrollment retry; first failure: {first:#}"))
        }
    })
}

fn configure_enrollment(command: &mut Command, enrollment: Option<Result<()>>) -> Result<()> {
    if !matches!(enrollment, Some(Ok(()))) {
        if let Some(Err(error)) = enrollment {
            eprintln!("SeedDesk could not enroll background work: {error:#}");
        }
        eprintln!(
            "SeedDesk background work uses per-process niceness only. {}",
            seeddesk::privileged_service::REPAIR
        );
        seeddesk::gate_priority::configure_nice_only_priority(command)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk::gate_priority::{
        BACKGROUND_WORK_ALLOWED_CPUS_ENV, BACKGROUND_WORK_CPU_IDLE_ENV,
        BACKGROUND_WORK_MINIMUM_NICE_ENV,
    };
    use std::ffi::OsStr;

    #[test]
    fn an_admitted_background_descendant_keeps_its_exact_group() {
        let root = std::path::Path::new("background.service");
        for group in [
            "/background.service",
            "/background.service/work",
            "/background.service/run-original/main",
        ] {
            assert!(in_background_tree(&format!("0::{group}\n"), root).unwrap());
        }
        for group in [
            "/",
            "/user.slice/run-original",
            "/background.service-lookalike/run-original",
        ] {
            assert!(!in_background_tree(&format!("0::{group}\n"), root).unwrap());
        }
        assert!(in_background_tree("1:cpu:/background.service", root).is_err());
        assert!(in_background_tree("0::/background.service/../other", root).is_err());
        assert!(in_background_tree("0::/background.service/run\n0::/other", root).is_err());
    }

    #[test]
    fn enrollment_retries_once_after_failure_and_never_waits_for_absence_or_success() {
        use std::cell::RefCell;

        for (available, outcomes, expected, succeeds) in [
            (false, vec![], vec![], None),
            (true, vec![true], vec!["attempt"], Some(true)),
            (
                true,
                vec![false, true],
                vec!["attempt", "wait", "attempt"],
                Some(true),
            ),
            (
                true,
                vec![false, false],
                vec!["attempt", "wait", "attempt"],
                Some(false),
            ),
        ] {
            let events = RefCell::new(Vec::new());
            let mut outcomes = outcomes.into_iter();
            let enrollment = enroll_with_retry(
                available,
                || {
                    events.borrow_mut().push("attempt");
                    if outcomes.next().expect("only the bounded attempts run") {
                        Ok(())
                    } else {
                        Err(anyhow::anyhow!("service busy"))
                    }
                },
                |delay| {
                    assert_eq!(delay, Duration::from_millis(2250));
                    events.borrow_mut().push("wait");
                },
            );
            assert_eq!(*events.borrow(), expected);
            assert_eq!(enrollment.is_some(), available);
            if let Some(succeeds) = succeeds {
                let enrollment = enrollment.unwrap();
                assert_eq!(enrollment.is_ok(), succeeds);
                if let Err(error) = enrollment {
                    let detail = format!("{error:#}");
                    assert!(
                        detail.contains("background enrollment retry; first failure: service busy")
                    );
                    assert!(detail.ends_with(": service busy"));
                }
            }
        }
    }

    #[test]
    fn refused_or_absent_enrollment_uses_niceness_and_withdraws_aggregate_claims() {
        for enrollment in [None, Some(Err(anyhow::anyhow!("service busy")))] {
            let mut command = Command::new("/usr/bin/true");
            configure_enrollment(&mut command, enrollment).unwrap();
            let environment = command.get_envs().collect::<Vec<_>>();
            for name in [
                BACKGROUND_WORK_SOCKET_ENV,
                BACKGROUND_WORK_CPU_IDLE_ENV,
                BACKGROUND_WORK_ALLOWED_CPUS_ENV,
            ] {
                assert!(environment.contains(&(OsStr::new(name), None)));
            }
            assert!(environment.contains(&(
                OsStr::new(BACKGROUND_WORK_MINIMUM_NICE_ENV),
                Some(OsStr::new("10"))
            )));
        }
        let mut command = Command::new("/usr/bin/true");
        configure_enrollment(&mut command, Some(Ok(()))).unwrap();
        assert_eq!(command.get_envs().count(), 0);
    }
}
