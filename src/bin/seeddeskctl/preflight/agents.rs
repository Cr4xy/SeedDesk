use crate::contract::{MAX_PROBE_STDERR_BYTES, SANDBOX_PROBE_TIMEOUT};
use crate::preflight::host::BWRAP_PATH;
use crate::process::bounded_command_output;
use crate::session::identity::SessionIdentity;
use anyhow::{bail, Context, Result};
use seeddesk::host_repairs::repair;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Desktop startup checks only the infrastructure Mutator needs to open.
/// Provider selection and setup belong to the replaceable Mutator.
pub(crate) fn verify_mutator_software_contract(identity: &SessionIdentity) -> Result<()> {
    let mut sandbox = seeddesk::sandbox::namespace_command(BWRAP_PATH);
    sandbox.env_clear().args([
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/",
        "/",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/run",
        "--tmpfs",
        "/tmp",
        "--clearenv",
        "--setenv",
        "HOME",
        "/tmp/seeddesk-preflight-home",
        "--dir",
        "/tmp/seeddesk-preflight-home",
        "--",
        "/bin/true",
    ]);
    bounded_command_output(
        &mut sandbox,
        "required Bubblewrap sandbox probe",
        SANDBOX_PROBE_TIMEOUT,
        4096,
        MAX_PROBE_STDERR_BYTES,
        Some(identity),
    )
    .with_context(|| {
        format!(
            "exact {BWRAP_PATH} cannot create SeedDesk's filesystem/PID sandbox as desktop UID {}. {}",
            identity.uid,
            namespace_probe_advice_at(Path::new("/"))
        )
    })?;
    for face in seeddesk::system_fonts::SystemFont::ALL {
        let font = face.path();
        if !font.is_file() {
            let tried = face
                .candidates()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let verify = face
                .candidates()
                .map(|path| format!("test -f {}", path.display()))
                .collect::<Vec<_>>()
                .join(" || ");
            bail!("required interface font is missing or is not a regular file; tried {tried}. Repair: {repair}. Verify: {verify}", repair = repair(&["interface-fonts"], false));
        }
    }
    Ok(())
}

/// Diagnose the policy actually exposed by the running kernel. Hardened kernels
/// can disable namespaces without AppArmor, and other kernels omit these knobs.
/// This is advice after the real UID probe failed, never permission to bypass it.
fn namespace_probe_advice_at(root: &Path) -> String {
    let mut observed = Vec::new();
    let mut apparmor_restricts = false;
    let mut blocked = Vec::new();
    for setting in [
        "kernel.unprivileged_userns_clone",
        "user.max_user_namespaces",
        "user.max_pid_namespaces",
        "kernel.apparmor_restrict_unprivileged_userns",
    ] {
        let path = root.join("proc/sys").join(setting.replace('.', "/"));
        let value = fs::read_to_string(path)
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok());
        if setting == "kernel.apparmor_restrict_unprivileged_userns" {
            apparmor_restricts = value.is_some_and(|value| value != 0);
        } else if value == Some(0) {
            blocked.push(setting);
        }
        observed.push(match value {
            Some(value) => format!("{setting}={value}"),
            None => format!("{setting} unavailable"),
        });
    }
    let mut repairs = Vec::new();
    if apparmor_restricts {
        repairs.push("AppArmor restricts unprivileged user namespaces; run sudo make run-fast in the SeedDesk checkout to install/load its targeted AppArmor namespace exception, keeping the host-wide restriction enabled, then retry make run-fast without sudo".to_owned());
    }
    if !blocked.is_empty() {
        repairs.push(format!("the host kernel policy disables the required namespaces through {}; ask the host administrator to allow SeedDesk's user/PID namespaces through these controls", blocked.join(", ")));
    }
    if repairs.is_empty() {
        repairs.push("no exposed namespace control establishes the cause; inspect the Bubblewrap probe error and the account's user/PID namespace limits".to_owned());
    }
    format!(
        "Kernel settings: {}. Repair: {}",
        observed.join(", "),
        repairs.join("; ")
    )
}

pub(crate) fn verify_project_root(project_root: &Path, identity: &SessionIdentity) -> Result<()> {
    let text = project_root.to_string_lossy();
    if !project_root.is_absolute()
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'.'))
    {
        bail!(
            "project root {} is not an absolute systemd-safe path",
            project_root.display()
        );
    }
    let metadata = fs::metadata(project_root)
        .with_context(|| format!("stat project root {}", project_root.display()))?;
    if !metadata.is_dir() || metadata.uid() != identity.uid {
        bail!(
            "project root {} must be a directory owned by {} (UID {})",
            project_root.display(),
            identity.user,
            identity.uid
        );
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--show-toplevel", "--verify", "HEAD^{commit}"])
        .uid(identity.uid)
        .gid(identity.gid)
        .env("HOME", &identity.home)
        .output()
        .with_context(|| {
            format!(
                "run git in project root {} as {}. Repair: {repair}. Then initialize or clone a Git worktree with at least one commit there. Verify: sudo -u {} git -C {} rev-parse --show-toplevel --verify HEAD^{{commit}}",
                project_root.display(),
                identity.user,
                identity.user,
                project_root.display(), repair = repair(&["source-control"], false))
        })?;
    if !output.status.success() {
        bail!(
            "project root {} is not a Git worktree with a committed HEAD accessible to {}: {}. Repair: initialize or clone a Git worktree and create its initial commit as that user. Verify: sudo -u {} git -C {} rev-parse --show-toplevel --verify HEAD^{{commit}}",
            project_root.display(),
            identity.user,
            String::from_utf8_lossy(&output.stderr).trim(),
            identity.user,
            project_root.display()
        );
    }
    let git_output =
        String::from_utf8(output.stdout).context("git project root output is not UTF-8")?;
    let mut lines = git_output.lines();
    let reported_root = PathBuf::from(
        lines
            .next()
            .context("git did not report the worktree top level")?,
    );
    let head = lines.next().context("git did not report committed HEAD")?;
    if !(40..=64).contains(&head.len())
        || !head.bytes().all(|byte| byte.is_ascii_hexdigit())
        || lines.next().is_some()
    {
        bail!(
            "git returned a malformed worktree/HEAD identity for {}",
            project_root.display()
        );
    }
    if fs::canonicalize(&reported_root)? != fs::canonicalize(project_root)? {
        bail!(
            "project root {} is inside Git worktree {}, not its top level. Repair: pass the worktree top level to make run. Verify: sudo -u {} git -C {} rev-parse --show-toplevel --verify HEAD^{{commit}}",
            project_root.display(),
            reported_root.display(),
            identity.user,
            project_root.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(root: &Path, setting: &str, value: &str) {
        let path = root.join("proc/sys").join(setting.replace('.', "/"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, value).unwrap();
    }

    #[test]
    fn namespace_advice_reports_kernel_restrictions_without_assuming_apparmor() {
        let fixture = tempfile::tempdir().unwrap();
        policy(fixture.path(), "kernel.unprivileged_userns_clone", "0\n");
        policy(fixture.path(), "user.max_user_namespaces", "0\n");
        policy(fixture.path(), "user.max_pid_namespaces", "12\n");
        let advice = namespace_probe_advice_at(fixture.path());
        assert!(advice.contains("kernel.unprivileged_userns_clone=0"));
        assert!(advice.contains("user.max_user_namespaces=0"));
        assert!(advice.contains("user.max_pid_namespaces=12"));
        assert!(advice.contains("host kernel policy"));
        assert!(!advice.contains("targeted AppArmor namespace exception"));
        policy(
            fixture.path(),
            "kernel.apparmor_restrict_unprivileged_userns",
            "1\n",
        );
        assert!(namespace_probe_advice_at(fixture.path())
            .contains("targeted AppArmor namespace exception"));
        policy(
            fixture.path(),
            "kernel.apparmor_restrict_unprivileged_userns",
            "0\n",
        );
        assert!(!namespace_probe_advice_at(fixture.path())
            .contains("targeted AppArmor namespace exception"));
    }

    #[test]
    fn missing_or_unreadable_namespace_settings_are_not_invented() {
        let fixture = tempfile::tempdir().unwrap();
        policy(
            fixture.path(),
            "kernel.unprivileged_userns_clone",
            "unknown\n",
        );
        fs::create_dir_all(fixture.path().join("proc/sys/user/max_pid_namespaces")).unwrap();
        let advice = namespace_probe_advice_at(fixture.path());
        for setting in [
            "kernel.unprivileged_userns_clone",
            "user.max_user_namespaces",
            "user.max_pid_namespaces",
        ] {
            assert!(advice.contains(&format!("{setting} unavailable")));
        }
        assert!(!advice.contains("targeted AppArmor namespace exception"));
        assert!(advice.contains("no exposed namespace control establishes the cause"));
        assert!(!advice.contains("allow unprivileged user namespaces"));
    }

    #[test]
    fn apparmor_restriction_advice_leads_with_the_targeted_exception() {
        let fixture = tempfile::tempdir().unwrap();
        policy(fixture.path(), "kernel.unprivileged_userns_clone", "1\n");
        policy(fixture.path(), "user.max_user_namespaces", "1024\n");
        policy(fixture.path(), "user.max_pid_namespaces", "1024\n");
        policy(
            fixture.path(),
            "kernel.apparmor_restrict_unprivileged_userns",
            "1\n",
        );
        let advice = namespace_probe_advice_at(fixture.path());
        assert!(advice.contains("Repair: AppArmor restricts unprivileged user namespaces"));
        assert!(advice.contains("targeted AppArmor namespace exception"));
        assert!(advice.contains("keeping the host-wide restriction enabled"));
        assert!(advice.contains("run sudo make run-fast in the SeedDesk checkout"));
        assert!(advice.contains("then retry make run-fast without sudo"));
        assert!(!advice.contains("launch the updated SeedDesk"));
        assert!(!advice.contains("host kernel policy disables"));
    }
}
