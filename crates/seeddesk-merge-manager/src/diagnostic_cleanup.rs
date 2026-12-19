//! Independent, bounded maintenance for the configured canonical checkout.
use super::*;

// The small Python coordinator persists due/progress state. This wakeup is
// merely a clock tick, so repeated daemon restarts cannot postpone cleanup.
const INTERVAL: Duration = Duration::from_secs(60);
const PASS_LIMIT: Duration = Duration::from_secs(5 * 150 + 30);

fn cleanup_arguments(root: &Path) -> Vec<OsString> {
    vec![
        "-B".into(),
        root.join("scripts/background_maintenance.py")
            .into_os_string(),
        "--root".into(),
        root.as_os_str().to_owned(),
        "--apply".into(),
    ]
}

pub(super) fn run_cleanup_pass(shared: &Shared) -> Result<GitOutput> {
    // Every collector the pass runs is background work: it competed with the
    // person's desktop at ordinary priority for nothing the desktop needs.
    run_managed_background_command_with_timeout(
        shared,
        &shared.paths.repository_root,
        Path::new("/usr/bin/python3"),
        cleanup_arguments(&shared.paths.repository_root),
        "bounded background maintenance",
        PASS_LIMIT,
    )
}

pub(super) fn maintenance_loop(shared: Arc<Shared>) {
    maintenance_loop_with_runner(&shared, run_cleanup_pass);
}

pub(super) fn maintenance_loop_with_runner(
    shared: &Shared,
    mut run_cleanup: impl FnMut(&Shared) -> Result<GitOutput>,
) {
    let mut due = seeddesk_core::clock::behaviour();
    loop {
        let wait = (|| -> Result<bool> {
            let state = shared.lock_state()?;
            let (state, _) = seeddesk_wait::wait_condvar_until(
                &shared.changed,
                state,
                &|| {
                    let remaining =
                        due.saturating_duration_since(seeddesk_core::clock::behaviour());
                    (!remaining.is_zero()).then_some(remaining)
                },
                |state| state.shutdown || seeddesk_core::clock::behaviour() >= due,
            );
            Ok(state.shutdown)
        })();
        if !matches!(wait, Ok(false)) {
            return;
        }
        // This worker never owns the Git operation mutex or a build slot. The
        // script takes nonblocking trace locks and lowers its own CPU priority.
        let result = run_cleanup(shared);
        match result {
            Ok(output) if output.status.success() => {}
            Ok(output) => eprintln!(
                "Background maintenance retained uncertain files: {} {}",
                output.stdout, output.stderr
            ),
            Err(error) => eprintln!("Background maintenance stopped conservatively: {error:#}"),
        }
        due = seeddesk_core::clock::behaviour() + INTERVAL;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_uses_configured_checkout_as_one_argument() {
        for root in [
            "/arbitrary clone/repository one",
            "/another/place/other-name",
        ] {
            let root = Path::new(root);
            let args = cleanup_arguments(root);
            assert_eq!(args[1], root.join("scripts/background_maintenance.py"));
            assert_eq!(args[3], root);
            assert_eq!(args.last().unwrap(), "--apply");
        }
        assert_eq!(INTERVAL, Duration::from_secs(60));
        assert!(PASS_LIMIT > Duration::from_secs(5 * 150));
    }
}
