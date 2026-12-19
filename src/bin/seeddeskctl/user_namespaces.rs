//! Permit namespace creation without disabling Ubuntu's host-wide restriction.
use anyhow::{ensure, Context, Result};
use seeddesk::system_executables::resolved_system_executable;
pub(crate) use seeddesk::system_executables::APPARMOR_PARSER_PATH as PARSER;
use std::{fs, path::Path, process::Command};

pub(crate) const PROFILE_PATH: &str = seeddesk::locations::USER_NAMESPACE_PROFILE_PATH;
#[cfg(test)]
pub(crate) const EXEC_CONTENTS: &str = include_str!("userns/seeddesk-userns-exec");

pub(crate) fn profile_contents() -> String {
    include_str!("userns/seeddesk-host-userns").to_owned()
}

pub(crate) fn install(installer: &mut crate::footprint::Installer) -> Result<()> {
    // Scratch-root tests model an enabled host; real hosts without AppArmor skip publishing an
    // unused profile dir.
    let host_root = installer.path("/")? == Path::new("/");
    let enabled = !host_root || apparmor_enabled()?;
    if host_root {
        crate::trust::verify_stable_system_executable(
            Path::new(seeddesk::sandbox::USER_NAMESPACE_EXEC),
            "package-owned user namespace entry",
        )?;
        if enabled {
            use std::{
                io::Read,
                os::unix::fs::{MetadataExt, OpenOptionsExt},
            };
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(PROFILE_PATH)?;
            let metadata = file.metadata()?;
            let expected = profile_contents();
            ensure!(
                metadata.is_file()
                    && metadata.uid() == 0
                    && metadata.nlink() == 1
                    && metadata.mode() & 0o7777 == 0o644
                    && metadata.len() == expected.len() as u64,
                "unsafe package-owned namespace profile; run sudo make run-fast"
            );
            let mut content = String::new();
            file.take(expected.len() as u64 + 1)
                .read_to_string(&mut content)?;
            ensure!(
                content == expected,
                "installed namespace policy is older than this checkout; run sudo make run-fast"
            );
        }
    } else {
        #[cfg(test)]
        install_files(installer, enabled)?;
        #[cfg(not(test))]
        anyhow::bail!("namespace package verification uses only the host root");
    }
    if host_root && enabled {
        let parser = resolved_system_executable(PARSER, "AppArmor parser")?;
        crate::process::command_output(
            Command::new(parser).args(["--replace", "--skip-cache", PROFILE_PATH]),
            "load SeedDesk's AppArmor namespace exception",
        )
        .context("Repair: install the apparmor package and enable the host AppArmor service, then launch SeedDesk again; no global user-namespace sysctl exception is required")?;
    }
    Ok(())
}

#[cfg(test)]
fn install_files(installer: &mut crate::footprint::Installer, apparmor: bool) -> Result<()> {
    installer.ensure_directory(seeddesk::locations::USER_NAMESPACE_DIRECTORY)?;
    crate::footprint::atomic_write(
        &installer.path(seeddesk::sandbox::USER_NAMESPACE_EXEC)?,
        EXEC_CONTENTS.as_bytes(),
        0o755,
    )?;
    installer.verify_executable(seeddesk::sandbox::USER_NAMESPACE_EXEC)?;
    if apparmor {
        installer.ensure_directory("/etc/apparmor.d")?;
        crate::footprint::atomic_write(
            &installer.path(PROFILE_PATH)?,
            profile_contents().as_bytes(),
            0o644,
        )?;
    }
    Ok(())
}

fn apparmor_enabled() -> Result<bool> {
    apparmor_enabled_at(Path::new("/"))
}

fn apparmor_enabled_at(root: &Path) -> Result<bool> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Policy {
        version: u32,
        enabled_parameter: String,
        enabled_value: String,
    }
    let policy: Policy =
        serde_json::from_str(include_str!("../../../config/user-namespace-policy.json"))?;
    ensure!(
        policy.version == 1
            && policy.enabled_parameter.starts_with("/sys/")
            && !Path::new(&policy.enabled_parameter)
                .components()
                .any(|component| component == std::path::Component::ParentDir)
            && !policy.enabled_value.is_empty()
            && policy.enabled_value.trim() == policy.enabled_value,
        "invalid user namespace capability definition"
    );
    match fs::read_to_string(root.join(policy.enabled_parameter.trim_start_matches('/'))) {
        Ok(value) => Ok(value.trim() == policy.enabled_value),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("inspect host AppArmor support"),
    }
}

#[cfg(test)]
#[path = "user_namespaces_tests.rs"]
mod tests;
