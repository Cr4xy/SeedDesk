//! Fixed sudo-only publisher; account launches only inspect the installed policy.
use super::{launch_mode, pam_policy, policy, sys, wire::invalid};
use std::{
    ffi::CStr,
    fs::{self, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStringExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, UNIX_EPOCH},
};
pub const DEFAULT: &str = "/usr/lib/seeddesk/unlock/default-service";
const PRIVATE: &str = "/var/lib/seeddesk/pam/seeddesk-unlock";
const STAMP: &str = "/var/lib/seeddesk/pam/host-policy-v1";

/// One unlock service the package carries a default for: its PAM name, the
/// package's template and the private file publication writes.
struct Service {
    name: &'static str,
    template: &'static str,
    private: &'static str,
    /// Only the password is required. The device services arrived later, so a
    /// package that predates them still publishes its password default.
    required: bool,
}

/// The password service, then the device services the lock screen runs
/// beside it. Each is published, verified and overridden on its own.
const SERVICES: [Service; 3] = [
    Service {
        name: "seeddesk-unlock",
        template: DEFAULT,
        private: PRIVATE,
        required: true,
    },
    Service {
        name: "seeddesk-unlock-fingerprint",
        template: "/usr/lib/seeddesk/unlock/fingerprint-service",
        private: "/var/lib/seeddesk/pam/seeddesk-unlock-fingerprint",
        required: false,
    },
    Service {
        name: "seeddesk-unlock-security-key",
        template: "/usr/lib/seeddesk/unlock/security-key-service",
        private: "/var/lib/seeddesk/pam/seeddesk-unlock-security-key",
        required: false,
    },
];

/// The package's template for one service, or `None` for an optional service
/// the installed package does not carry. A service an administrator or vendor
/// configured is theirs, and has nothing to publish.
fn publishable(service: &Service) -> io::Result<Option<Vec<u8>>> {
    if overridden(service.name)? {
        return Ok(None);
    }
    match read(Path::new(service.template), 65536)? {
        Some(bytes) => Ok(Some(bytes)),
        None if service.required => Err(invalid("the package unlock default is missing")),
        None => Ok(None),
    }
}
const HELPER: &str = "/usr/lib/seeddesk/spawner/seeddesk-spawner";

fn read(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let Some(parent) = launch_mode::protected_parent(path, |uid| uid == 0)? else {
        return Ok(None);
    };
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC | 0x800)
        .open(
            PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd())).join(
                path.file_name()
                    .ok_or_else(|| invalid("unlock file has no name"))?,
            ),
        ) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o7777 != 0o644
        || metadata.nlink() != 1
        || metadata.len() > limit
    {
        return Err(invalid(
            "the installed unlock policy must be a bounded root-owned regular file at mode 0644",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("unlock policy exceeded its size bound"));
    }
    Ok(Some(bytes))
}
fn overridden(name: &str) -> io::Result<bool> {
    for path in [
        format!("/etc/pam.d/{name}"),
        format!("/usr/lib/pam.d/{name}"),
    ] {
        match fs::symlink_metadata(path) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}
pub fn verify_account() -> io::Result<String> {
    let account = policy::Account::configured()?;
    if sys::euid() != account.uid {
        return Err(invalid(
            "unlock validation runs only as the installed account",
        ));
    }
    let user = unsafe { sys::getpwuid(account.uid) };
    if user.is_null() {
        return Err(invalid("unlock validation has no NSS home"));
    }
    let home = PathBuf::from(std::ffi::OsString::from_vec(
        unsafe { CStr::from_ptr((*user).directory) }
            .to_bytes()
            .to_vec(),
    ));
    // One fingerprint over every service this host will publish, so a change
    // to any of their included stacks makes the host step due again.
    let mut combined = std::collections::hash_map::DefaultHasher::new();
    for service in &SERVICES {
        let Some(bytes) = publishable(service)? else {
            continue;
        };
        let config = std::str::from_utf8(&bytes)
            .map_err(|_| invalid("the package unlock default is damaged"))?;
        let fingerprint = pam_policy::scan_fingerprint(
            Path::new("/"),
            Path::new(service.private),
            Some(Path::new("/var/lib/seeddesk/pam")),
            Some(config),
            &home,
        )?;
        (service.name, fingerprint).hash(&mut combined);
    }
    Ok(format!("{:016x}\n", combined.finish()))
}
fn verified_fingerprint() -> io::Result<String> {
    if sys::euid() != 0 {
        return verify_account();
    }
    let account = policy::Account::configured()?;
    // Root never checks account-owned encryption markers or account access to
    // PAM stacks. The same fixed helper does that after the complete drop.
    let mut command = Command::new(HELPER);
    command
        .arg("--verify-unlock-policy")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    unsafe {
        command.pre_exec(move || {
            account.initialize_groups()?;
            account.drop_credentials()?;
            close_validation_descriptors()
        });
    }
    let mut child = command.spawn()?;
    let result = (|| {
        let deadline = sys::watchdog() + Duration::from_secs(60);
        loop {
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(invalid(
                        "unlock policy failed account validation; configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md",
                    ));
                }
                let mut text = String::new();
                child
                    .stdout
                    .take()
                    .ok_or_else(|| invalid("unlock validation has no result"))?
                    .take(33)
                    .read_to_string(&mut text)?;
                if text.len() != 17
                    || !text.as_bytes()[..16]
                        .iter()
                        .all(|byte| byte.is_ascii_hexdigit())
                    || !text.ends_with('\n')
                {
                    return Err(invalid("unlock validation returned an invalid fingerprint"));
                }
                return Ok(text);
            }
            if sys::watchdog() >= deadline {
                return Err(invalid(
                    "unlock policy account validation stalled; the installed policy was left in place",
                ));
            }
            #[allow(clippy::disallowed_methods)] // sleep: exempt standalone child completion wait
            std::thread::sleep(Duration::from_millis(25));
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}
fn close_validation_descriptors() -> io::Result<()> {
    if unsafe { sys::syscall(sys::SYS_CLOSE_RANGE, 3u32, u32::MAX, 0u32) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
pub fn current() -> io::Result<bool> {
    let mut defaults = Vec::new();
    for service in &SERVICES {
        if let Some(default) = publishable(service)? {
            defaults.push((service, default));
        }
    }
    if defaults.is_empty() {
        return Ok(true);
    }
    let fingerprint = verified_fingerprint()?;
    for (service, default) in &defaults {
        if read(Path::new(service.private), 65536)?.as_ref() != Some(default) {
            return Ok(false);
        }
    }
    Ok(read(Path::new(STAMP), 32)?.as_deref() == Some(fingerprint.as_bytes()))
}
pub fn publish() -> io::Result<()> {
    let account = policy::Account::configured()?;
    if sys::euid() != 0
        || std::env::var("SUDO_UID")
            .ok()
            .and_then(|uid| uid.parse::<u32>().ok())
            != Some(account.uid)
    {
        return Err(invalid(
            "refresh the unlock policy only through sudo make run-fast",
        ));
    }
    let mut defaults = Vec::new();
    for service in &SERVICES {
        if let Some(default) = publishable(service)? {
            defaults.push((service, default));
        }
    }
    if defaults.is_empty() {
        return Ok(());
    }
    let fingerprint = verified_fingerprint()?;
    prepare_parent()?;
    // Validate any old file before replacing it, preserving the controller's
    // refusal of symlinks, non-regular files and writable policy.
    for (service, _) in &defaults {
        let _ = read(Path::new(service.private), 65536)?;
    }
    let _ = read(Path::new(STAMP), 32)?;
    for (service, default) in &defaults {
        atomic(Path::new(service.private), default)?;
    }
    atomic(Path::new(STAMP), fingerprint.as_bytes())
}
fn prepare_parent() -> io::Result<()> {
    for path in ["/var/lib/seeddesk", "/var/lib/seeddesk/pam"] {
        let path = Path::new(path);
        let parent = launch_mode::writable_parent(path, |uid| uid == 0)?
            .ok_or_else(|| invalid("unlock policy root parent is missing"))?;
        let target = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()))
            .join(path.file_name().unwrap());
        match fs::create_dir(&target) {
            Ok(()) => {
                fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
                parent.sync_all()?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        // The next descriptor walk verifies ownership/mode and rejects links.
        launch_mode::protected_parent(&path.join("check"), |uid| uid == 0)?
            .ok_or_else(|| invalid("unlock policy directory is missing"))?;
    }
    Ok(())
}
fn atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = launch_mode::writable_parent(path, |uid| uid == 0)?
        .ok_or_else(|| invalid("unlock policy directory is missing"))?;
    let anchor = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
    let name = format!(
        ".unlock-{}-{}",
        std::process::id(),
        sys::report_wall()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
    );
    let temporary = anchor.join(name);
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, anchor.join(path.file_name().unwrap()))?;
        parent.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_validation_drops_the_canonical_lease_and_other_inherited_fds() {
        use std::os::fd::{AsFd, AsRawFd};
        let held = tempfile::tempfile().unwrap();
        let fd = held.as_raw_fd();
        let flags = sys::descriptor_flags(held.as_fd()).unwrap();
        sys::set_descriptor_flags(held.as_fd(), 0).unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "test ! -e /proc/self/fd/$1", "unlock-validation"])
            .arg(fd.to_string());
        unsafe {
            command.pre_exec(close_validation_descriptors);
        }
        let output = command.output();
        sys::set_descriptor_flags(held.as_fd(), flags).unwrap();
        assert!(output.unwrap().status.success());
    }
    #[test]
    fn loaded_only_apparmor_removal_warns_without_blocking_package_removal() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let profiles = root.path().join("profiles");
        let parser = root.path().join("apparmor_parser");
        let grep = root.path().join("grep");
        std::os::unix::fs::symlink("/usr/bin/grep", grep).unwrap();
        seeddesk_root_atomic_file::write(&profiles, "seeddesk-host-userns (enforce)\n").unwrap();
        let script = include_str!("../package/userns/prerm").replace(
            "/sys/kernel/security/apparmor/profiles",
            profiles.to_str().unwrap(),
        );
        let run = || {
            Command::new("/bin/sh")
                .args(["-c", &script, "prerm", "remove"])
                .env("PATH", root.path())
                .output()
                .unwrap()
        };
        let absent = run();
        assert!(absent.status.success());
        assert!(String::from_utf8_lossy(&absent.stderr).contains("removal continues"));
        seeddesk_root_atomic_file::write(&parser, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&parser, fs::Permissions::from_mode(0o755)).unwrap();
        let failed = run();
        assert!(failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("removal continues"));
        seeddesk_root_atomic_file::write(&profiles, "another-profile (enforce)\n").unwrap();
        let unloaded = run();
        assert!(unloaded.status.success());
        assert!(unloaded.stderr.is_empty());
    }
    #[test]
    fn fingerprints_detect_changed_host_stacks_and_refuse_silent_counters() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("etc/pam.d")).unwrap();
        let stack = root.join("etc/pam.d/common-auth");
        seeddesk_root_atomic_file::write(&stack, "auth required pam_unix.so\n").unwrap();
        let config = "auth include /etc/pam.d/common-auth\n";
        let scan =
            || pam_policy::scan_fingerprint(root, &root.join("private"), None, Some(config), root);
        let initial = scan().unwrap();
        assert_eq!(scan().unwrap(), initial);
        seeddesk_root_atomic_file::write(&stack, "auth required pam_unix.so try_first_pass\n")
            .unwrap();
        assert_ne!(scan().unwrap(), initial);
        seeddesk_root_atomic_file::write(&stack, "auth optional pam_faillock.so\n").unwrap();
        assert!(scan().unwrap_err().to_string().contains("silently skip"));
    }
}
