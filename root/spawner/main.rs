//! Package-owned root component: the console opener, the display-manager
//! preparer, the session guard, the background holder and fixed maintenance.
//! It has no runtime generation dependency and serves no socket of its own.
mod background;
mod background_policy;
mod capability;
mod cleanup;
mod console;
mod display_manager;
use seeddesk_root_spawner_interface::frame;
mod free_time;
mod guard;
mod held_clock;
use seeddesk_root_spawner_interface::launch_mode;
mod login;
mod memory_protection;
mod mounts;
mod pam_policy;
mod policy;
mod runtime;
mod selinux;
mod session;
mod spawn;
mod sys;
mod unlock_policy;
mod wire;

use std::{io, time::Duration};
use wire::invalid;
fn invocation(arguments: &[std::ffi::OsString]) -> io::Result<()> {
    match arguments {
        [mode]
            if matches!(
                mode.to_str(),
                Some(
                    "--maintenance-stop"
                        | "--maintenance-recover"
                        | "--unlock-policy-status"
                        | "--publish-unlock-policy"
                        | "--verify-unlock-policy"
                        | "--broker-launch-mode"
                        | "--display-manager-adoption-ready"
                        | "--prepare-host-runtime"
                        | "--background-work-holder"
                        | "--prepare-display-manager-login"
                        | "--return-dedicated-cores"
                        | "--hand-over-console-openers"
                        | "--reconcile-background-work"
                )
            ) =>
        {
            Ok(())
        }
        [mode, _account] if mode == "--console-login" => Ok(()),
        // Only an opener handing its login to the installed one adds these.
        [mode, _account, flag, _version, _state]
            if mode == "--console-login" && flag == console::CONTINUE_ARGUMENT =>
        {
            Ok(())
        }
        _ => Err(invalid("unknown or malformed fixed spawner invocation")),
    }
}
fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if let Err(error) = invocation(&arguments) {
        eprintln!("seeddesk-spawner: {error}");
        std::process::exit(1);
    }
    let personality = arguments.first().cloned();
    if let Some(mode @ ("--maintenance-stop" | "--maintenance-recover")) =
        personality.as_ref().and_then(|value| value.to_str())
    {
        let result = (|| {
            if !maintenance_authorized(sys::euid(), std::env::args_os().count()) {
                return Err(invalid("fixed root maintenance accepts no payload"));
            }
            if mode == "--maintenance-recover" {
                // No root process keeps custody of a login's storage: what an
                // earlier package's service left in /run ends with the boot.
                return Ok(());
            }
            let mut account = policy::Account::configured()?;
            let Some(scope) = recorded_live_scope()? else {
                return Ok(());
            };
            account.adopt(scope)?;
            let facts = login::maintenance_facts(&account)?;
            cleanup::maintenance_end(&account)?;
            let deadline = sys::watchdog() + Duration::from_secs(30);
            while recorded_live_scope()?.is_some() {
                if sys::watchdog() >= deadline {
                    return Err(invalid("recorded login did not retire"));
                }
                // Kernel scope removal has no waitable descriptor. Each poll
                // is bounded and the entire observation has a fixed deadline.
                unsafe {
                    sys::poll(std::ptr::null_mut(), 0, 50);
                }
            }
            let _ = login::retire_record(&facts);
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("SeedDesk maintenance refused: {error}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(
        mode @ ("--unlock-policy-status" | "--publish-unlock-policy" | "--verify-unlock-policy"),
    ) = personality.as_ref().and_then(|value| value.to_str())
    {
        if std::env::args_os().count() != 2 {
            std::process::exit(1);
        }
        let result = match mode {
            "--publish-unlock-policy" => unlock_policy::publish().map(|_| 0),
            "--verify-unlock-policy" => unlock_policy::verify_account().map(|fingerprint| {
                print!("{fingerprint}");
                0
            }),
            _ => unlock_policy::current().map(|current| if current { 0 } else { 3 }),
        };
        let status = match result {
            Ok(3) => {
                eprintln!(
                    "SeedDesk's private unlock policy needs refreshing after the host policy changed. Run sudo make run-fast; logins continue."
                );
                3
            }
            Ok(status) => status,
            Err(error) => {
                eprintln!(
                    "SeedDesk's unlock policy could not be verified: {error}. Run sudo make run-fast, or repair /etc/pam.d/seeddesk-unlock; logins continue."
                );
                3
            }
        };
        std::process::exit(status);
    }
    if personality
        .as_ref()
        .is_some_and(|value| value == "--broker-launch-mode")
    {
        if std::env::args_os().count() != 2 {
            std::process::exit(1);
        }
        match launch_mode::read() {
            Ok(launch_mode::LaunchMode::Missing) => {
                println!("missing");
                eprintln!("{}", launch_mode::MISSING_RECORD_GUIDANCE);
            }
            Ok(launch_mode::LaunchMode::Account) => println!("account-v1"),
            Err(error) => {
                eprintln!(
                    "SeedDesk's host launch record could not be verified: {error}. Have an administrator inspect and repair /var/lib/seeddesk/broker-launch-mode-v1 manually. The record must be a root-owned, singly-linked regular file with mode 0644 and protected root-owned parents, containing exactly 'account-v1' followed by one newline, or be missing on a new installation. The administrator determines the host's state; setup never guesses."
                );
                std::process::exit(1);
            }
        }
        return;
    }
    if personality
        .as_ref()
        .is_some_and(|value| value == "--display-manager-adoption-ready")
    {
        if std::env::args_os().count() != 2 {
            eprintln!("seeddesk-spawner: the readiness command accepts no arguments");
            std::process::exit(1);
        }
        if capability::ready() {
            return;
        }
        eprintln!(
            "SeedDesk's display-manager login support is not installed; run sudo make run-fast."
        );
        std::process::exit(3);
    }
    let fixed = match personality.as_ref().and_then(|s| s.to_str()) {
        Some("--prepare-host-runtime") => Some(runtime::prepare()),
        Some("--background-work-holder") => Some(background::run()),
        Some(background::RECONCILE_ARGUMENT) => Some(background::reconcile()),
        Some("--console-login") => Some(console::run()),
        Some("--prepare-display-manager-login") => Some(display_manager::prepare_login()),
        Some("--hand-over-console-openers") => Some(console::hand_over_running()),
        Some(cleanup::RETURN_DEDICATED_ARGUMENT) => {
            if sys::euid() != 0 {
                Some(Err(invalid("returning dedicated cores requires root")))
            } else {
                cleanup::return_dedicated_cores();
                Some(Ok(()))
            }
        }
        _ => None,
    };
    if let Some(result) = fixed {
        if let Err(error) = result {
            eprintln!("seeddesk-spawner: {error}");
            std::process::exit(1);
        }
        return;
    }
    eprintln!("seeddesk-spawner: unknown fixed invocation");
    std::process::exit(1);
}

/// The login the fixed opener or preparer recorded, while its scope exists.
fn recorded_live_scope() -> io::Result<Option<std::path::PathBuf>> {
    match policy::Account::installed() {
        Ok(account) => Ok(Some(account.scope)),
        // No record, or one whose scope has retired.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
fn maintenance_authorized(uid: u32, argument_count: usize) -> bool {
    uid == 0 && argument_count == 2
}
#[cfg(test)]
#[test]
fn maintenance_needs_root_and_accepts_no_selector_or_payload() {
    assert!(maintenance_authorized(0, 2));
    for uid in [1, 1000, u32::MAX] {
        assert!(!maintenance_authorized(uid, 2));
    }
    let counts = [0, 1, 3, 4]; // theme-ratchet: content (argument counts)
    for count in counts {
        assert!(!maintenance_authorized(0, count));
    }
}

#[cfg(test)]
#[test]
fn only_known_argument_vectors_can_reach_the_fixed_service() {
    let classify = |words: &[&str]| {
        invocation(
            &words
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>(),
        )
    };
    assert!(classify(&[]).is_err(), "the component serves no socket");
    classify(&["--console-login", "account"]).unwrap();
    classify(&["--console-login", "account", "--continue", "v1", "state"]).unwrap();
    for words in [
        vec!["--unknown"],
        vec!["payload"],
        vec!["--reclaim-switch-staging"],
        vec!["--record-stop"],
        vec!["--console-login"],
        vec!["--console-login", "account", "payload"],
        vec!["--console-login", "account", "payload", "4"],
        vec!["--console-login", "account", "--return-to", "4"],
        vec!["--console-login", "account", "--continue", "v1"],
        vec!["--console-login", "account", "payload", "v1", "state"],
    ] {
        assert!(classify(&words).is_err(), "{words:?}");
    }
    for mode in [
        "--maintenance-stop",
        "--maintenance-recover",
        "--unlock-policy-status",
        "--publish-unlock-policy",
        "--verify-unlock-policy",
        "--broker-launch-mode",
        "--display-manager-adoption-ready",
        "--prepare-host-runtime",
        "--background-work-holder",
        "--prepare-display-manager-login",
        "--return-dedicated-cores",
        "--hand-over-console-openers",
        "--reconcile-background-work",
    ] {
        classify(&[mode]).unwrap();
        assert!(classify(&[mode, "payload"]).is_err());
    }
    use std::os::unix::ffi::OsStringExt;
    assert!(invocation(&[std::ffi::OsString::from_vec(vec![0xff])]).is_err());
}

// Execute the actual production cBPF instructions against seccomp_data. This
// checks the filter's decisions; it does not claim kernel installation proof.
#[cfg(test)]
pub(crate) fn evaluate_bpf(code: &[sys::Filter], data: &sys::SeccompData) -> u32 {
    let mut accumulator = 0;
    let mut pc = 0;
    for _ in 0..code.len() {
        let op = code.get(pc).expect("filter jumped outside its program");
        pc += 1;
        match op.code {
            0x20 => {
                accumulator = match op.k {
                    0 => data.nr as u32,
                    4 => data.arch,
                    offset @ 16..=60 if offset % 4 == 0 => {
                        let value = data.args[((offset - 16) / 8) as usize];
                        (value >> ((offset % 8) * 8)) as u32
                    }
                    _ => panic!("unexpected seccomp_data load {}", op.k),
                }
            }
            0x15 => pc += if accumulator == op.k { op.jt } else { op.jf } as usize,
            6 => return op.k,
            _ => panic!("unsupported BPF opcode {}", op.code),
        }
    }
    panic!("filter did not return");
}

// The tests take the launch lock through the controller's own typed
// acquisitions, to prove the spawner's share of them.
#[cfg(test)]
use seeddesk_root_lock_diagnostics as lock_diagnostics;
#[cfg(test)]
mod locations {
    pub const LAUNCH_OPERATION_LOCK_PATH: &str = "/run/lock/seeddesk-run.lock";
}
