//! Read the terminal's exact root-work decision away from UI rendering.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::{
    fs::File,
    io::Read,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Status {
    pub due: bool,
    pub package_due: bool,
    pub policy_due: bool,
    pub pending: bool,
    pub selected: bool,
    pub reason: String,
    pub error: bool,
}
impl Status {
    pub fn restart_blocked(&self) -> Option<&str> {
        (self.due || self.error || (self.pending && !self.selected)).then_some(self.reason.as_str())
    }
}
const CHECK: crate::clock::Watchdog = crate::clock::Watchdog::named("host.root_work_status");
const OUTPUT_LIMIT: u64 = 16384;
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGKILL);
        }
        let _ = self.0.wait();
    }
}
pub fn read(project: &Path) -> Result<Status> {
    read_with_bound(project, Duration::from_secs(60), false)
}
/// Check host-integrity and policy status while ignoring package-version drift
/// against canonical `HEAD`, used when explicitly pinned to a saved build.
pub fn read_host_policy(project: &Path) -> Result<Status> {
    read_with_bound(project, Duration::from_secs(60), true)
}
/// A login never waits out a stalled checkout check; it keeps installed bytes.
pub fn read_for_login(project: &Path) -> Result<Status> {
    read_with_bound(project, Duration::from_secs(5), false)
}
fn status_command(project: &Path, policy_only: bool) -> Command {
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-B"])
        .arg(project.join("scripts/root_work_status.py"))
        .arg("--root")
        .arg(project)
        .args(["--tier", "install", "--json"]);
    if policy_only {
        command.arg("--policy-only");
    }
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdin(Stdio::null())
        .process_group(0);
    command
}
fn read_with_bound(project: &Path, bound: Duration, policy_only: bool) -> Result<Status> {
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "root-work UI inspection runs as the account"
    );
    let output = tempfile::tempfile()?;
    let mut command = status_command(project, policy_only);
    let mut child = Running(
        command
            .stdout(Stdio::from(output.try_clone()?))
            .stderr(Stdio::from(output.try_clone()?))
            .spawn()
            .context("read SeedDesk's root-work status")?,
    );
    let deadline = CHECK.deadline(bound);
    loop {
        ensure!(output.metadata()?.len() <= OUTPUT_LIMIT, "SeedDesk's root-work check returned too much output; run sudo make run-fast to inspect it in the terminal");
        if child.0.try_wait()?.is_some() {
            break;
        }
        ensure!(
            !CHECK.expired(deadline),
            "SeedDesk's root-work check stalled; run sudo make run-fast in the terminal"
        );
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt child completion has no observer descriptor
        std::thread::sleep(Duration::from_millis(25));
    }
    let mut bytes = String::new();
    use std::os::fd::AsRawFd;
    // descriptor-path: in-process this process reopens its own output file for an independent
    // offset
    File::open(format!("/proc/self/fd/{}", output.as_raw_fd()))?
        .take(OUTPUT_LIMIT + 1)
        .read_to_string(&mut bytes)?;
    let line = bytes
        .lines()
        .rev()
        .find(|line| line.starts_with('{'))
        .context(
            "SeedDesk's root-work check returned no status; run sudo make run-fast in the terminal",
        )?;
    Ok(serde_json::from_str(line)?)
}
const LOGIN_NOTICE: &str = "login-build-notice-v1";
pub fn publish_login_notice(
    layout: &crate::locations::RuntimeLocations,
    notice: &str,
) -> Result<()> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "only the account publishes its login notice"
    );
    let root = crate::runtime_installation::open_directory(layout.private_root())?;
    let anchor = crate::runtime_installation::descriptor_path(&root);
    let mut file = tempfile::NamedTempFile::new_in(&anchor)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    let end = notice
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= 4096)
        .last()
        .unwrap_or(0);
    let notice = if notice.len() > 4096 {
        &notice[..end]
    } else {
        notice
    };
    file.write_all(notice.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(anchor.join(LOGIN_NOTICE))?;
    root.sync_all()?;
    Ok(())
}
pub fn login_notice(layout: &crate::locations::RuntimeLocations) -> Result<Option<String>> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let root = crate::runtime_installation::open_directory(layout.private_root())?;
    let path = crate::runtime_installation::descriptor_path(&root).join(LOGIN_NOTICE);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == layout.uid()
            && metadata.mode() & 0o7777 == 0o600
            && metadata.nlink() == 1
            && metadata.len() <= 4096,
        "login notice has unsafe ownership, type, permissions or size"
    );
    let mut notice = String::new();
    file.take(4097).read_to_string(&mut notice)?;
    ensure!(notice.len() <= 4096, "login notice grew past its bound");
    Ok((!notice.is_empty()).then_some(notice))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_notice_is_bounded_atomic_and_verified_on_its_descriptor() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let home = tempfile::tempdir().unwrap();
        let layout = crate::locations::RuntimeLocations::for_account(
            unsafe { libc::geteuid() },
            home.path(),
        )
        .unwrap();
        crate::runtime_installation::prepare_storage(&layout).unwrap();
        assert!(login_notice(&layout).unwrap().is_none());
        publish_login_notice(&layout, "Restored build old; run make run-fast.").unwrap();
        assert_eq!(
            login_notice(&layout).unwrap().unwrap(),
            "Restored build old; run make run-fast."
        );
        publish_login_notice(&layout, &"é".repeat(3000)).unwrap();
        assert_eq!(login_notice(&layout).unwrap().unwrap().len(), 4096);
        let path = layout.private_root().join(LOGIN_NOTICE);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(login_notice(&layout).is_err());
        publish_login_notice(&layout, "").unwrap();
        assert!(login_notice(&layout).unwrap().is_none());
        std::fs::remove_file(&path).unwrap();
        let unrelated = home.path().join("unrelated");
        seeddesk_atomic_file::write(&unrelated, "unchanged").unwrap();
        symlink(&unrelated, &path).unwrap();
        assert!(login_notice(&layout).is_err());
        publish_login_notice(&layout, "replacement").unwrap();
        assert_eq!(login_notice(&layout).unwrap().unwrap(), "replacement");
        assert_eq!(std::fs::read_to_string(unrelated).unwrap(), "unchanged");
        std::fs::hard_link(&path, home.path().join("alias")).unwrap();
        assert!(login_notice(&layout).is_err());
    }
    #[test]
    fn root_due_disables_restart_but_installed_pending_does_not() {
        for field in ["package_due", "policy_due"] {
            let status: Status = serde_json::from_value(
                serde_json::json!({"due":true, (field):true, "reason":"Run sudo make run-fast."}),
            )
            .unwrap();
            assert_eq!(status.restart_blocked(), Some("Run sudo make run-fast."));
        }
        let status: Status = serde_json::from_value(
            serde_json::json!({"selected":true, "pending":true, "reason":"Retained data is safe."}),
        )
        .unwrap();
        assert!(status.restart_blocked().is_none());
        assert!(Status {
            pending: true,
            reason: "End guarded programs or log out.".into(),
            ..Status::default()
        }
        .restart_blocked()
        .is_some());
        assert!(Status {
            error: true,
            reason: "Repair the protected mode record with sudo make run-fast.".into(),
            ..Status::default()
        }
        .restart_blocked()
        .is_some());
    }
    #[test]
    fn host_policy_command_adds_policy_only_flag_without_altering_default_command() {
        let project = Path::new("/tmp/seeddesk-fixture");
        let full: Vec<_> = status_command(project, false)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(!full.iter().any(|arg| arg == "--policy-only"));
        let policy: Vec<_> = status_command(project, true)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(policy.last().map(String::as_str), Some("--policy-only"));
    }
}
