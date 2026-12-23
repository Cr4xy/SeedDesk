//! Brings this account and every enabled gate runner server up to canonical's Rust pin, once as
//! the guardian starts.
//!
//! **Restart SeedDesk** installs a build kept for canonical's commit without running any of the
//! checkout's scripts, so neither `scripts/run.sh` nor `scripts/maintenance_controller.py`
//! prepares the toolchain on that route. The Mutator the restart starts does it here instead, with
//! the same `scripts/rust_toolchain_hosts.py` call. Jobs read each machine's `~/.rustup` read-only,
//! so this runs in the guardian, outside every sandbox.
//!
//! The account's own store is asked through its installed rustup, and a server already verified
//! for this exact pin is not reached, so an ordinary start uses no network. Two windows opened
//! together may both find something missing; rustup then installs the same thing twice.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use crate::diagnostic_line;

const SYNC_SCRIPT: &str = "scripts/rust_toolchain_hosts.py";

/// Set where the account's toolchain is not this process's to prepare: a Merge Manager validation
/// has a protected store of its own, and a Test Worker Pool job reads every store read-only.
const FOREIGN_STORE_VARIABLES: [&str; 2] = ["SEEDDESK_MERGE_TOOLCHAIN_ROOT", "SEEDDESK_JOB_ID"];

/// Starts the preparation in the background. No window waits for it, and nothing it reports stops
/// one: whatever stays missing is tried again by the next start or launch.
pub fn start(canonical_root: PathBuf) {
    let uid = unsafe { libc::geteuid() };
    if uid == 0
        || FOREIGN_STORE_VARIABLES
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return;
    }
    // The account's own home, as the script resolves it, whatever HOME says.
    let home = match seeddesk_core::authentication::identity::by_uid(uid) {
        Ok(account) => account.home,
        Err(error) => return unavailable(&format!("{error:#}")),
    };
    let Some(mut command) = sync_command(&canonical_root, &home) else {
        return;
    };
    let spawned = thread::Builder::new()
        .name("mutator-rust-toolchain".to_owned())
        .spawn(move || match command.status() {
            Ok(status) if status.success() => {}
            Ok(status) => unavailable(&status.to_string()),
            Err(error) => unavailable(&error.to_string()),
        });
    if let Err(error) = spawned {
        unavailable(&error.to_string());
    }
}

/// `None` without the script as a regular file of the checkout, and for an account without a
/// rustup store, which uses SeedDesk without building it: rustup would create a store and download
/// a compiler nothing there needs. The launch that builds SeedDesk creates the store.
///
/// Standard error is inherited rather than piped, so a window closed meanwhile never breaks an
/// installation in the middle.
fn sync_command(canonical_root: &Path, home: &Path) -> Option<Command> {
    let script = canonical_root.join(SYNC_SCRIPT);
    let is_script = script
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file());
    if !is_script || !home.join(".rustup/settings.toml").is_file() {
        return None;
    }
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-B"])
        .arg(script)
        .arg("--root")
        .arg(canonical_root)
        .args(["--pinned", "--cached", "--best-effort-servers"])
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    Some(command)
}

fn unavailable(reason: &str) {
    let _ = diagnostic_line(format!(
        "mutator_rust_toolchain_sync_failed reason={}\n",
        serde_json::to_string(reason).unwrap_or_default()
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_developing_account_runs_canonicals_own_script() {
        let directory = tempfile::tempdir().unwrap();
        let (home, root) = (directory.path().join("home"), directory.path().join("root"));
        std::fs::create_dir_all(home.join(".rustup")).unwrap();
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        let script = root.join(SYNC_SCRIPT);
        let elsewhere = directory.path().join("elsewhere.py");
        seeddesk_atomic_file::write(&elsewhere, "").unwrap();

        seeddesk_atomic_file::write(&script, "").unwrap();
        assert!(sync_command(&root, &home).is_none(), "no rustup store");
        seeddesk_atomic_file::write(home.join(".rustup/settings.toml"), "").unwrap();
        let command = sync_command(&root, &home).unwrap();
        assert_eq!(command.get_program(), "/usr/bin/python3");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "-I".as_ref(),
                "-B".as_ref(),
                script.as_os_str(),
                "--root".as_ref(),
                root.as_os_str(),
                "--pinned".as_ref(),
                "--cached".as_ref(),
                "--best-effort-servers".as_ref(),
            ]
        );

        std::fs::remove_file(&script).unwrap();
        assert!(sync_command(&root, &home).is_none(), "no script");
        std::os::unix::fs::symlink(&elsewhere, &script).unwrap();
        assert!(sync_command(&root, &home).is_none(), "a linked script");
    }
}
