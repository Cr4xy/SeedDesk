//! The launch receipt travels with the application, independently of worker reloads.
use std::{os::unix::process::ExitStatusExt, process::Command};

pub use seeddesk_desktop_applications::autostart_launch::{Launch, ARGUMENT};

pub fn record(path: &std::path::Path, message: &str) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let mode = std::fs::Permissions::from_mode(0o600);
    let mut file = seeddesk_atomic_file::Replacing::create_exact(path)?;
    file.file().set_permissions(mode.clone())?;
    file.write_all(message.as_bytes())?;
    file.commit_with_permissions(mode)
}

pub fn run(
    launch: &Launch,
    activate: impl FnOnce(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        launch.report.is_absolute() && launch.command.len() <= 256,
        "invalid startup launch"
    );
    let result = (|| -> anyhow::Result<()> {
        record(&launch.report, "starting")?;
        if let Some(name) = &launch.dbus_name {
            // The activation method's error is reported; the holder retains
            // the private bus until the service releases its name.
            activate(name)?;
        } else {
            let (program, args) = launch
                .command
                .split_first()
                .ok_or_else(|| anyhow::anyhow!("missing startup command"))?;
            let mut command = Command::new(program);
            command.args(args);
            // Startup must not inherit a token from an unrelated recent key.
            command
                .env_remove("XDG_ACTIVATION_TOKEN")
                .env_remove("DESKTOP_STARTUP_ID");
            if let Some(directory) = &launch.directory {
                command.current_dir(directory);
            }
            let mut child = command.spawn()?;
            // A failed receipt must not abandon a live child.
            let receipt = record(&launch.report, "running");
            let status = child.wait()?;
            receipt?;
            if !status.success() {
                let result = status
                    .code()
                    .map(|code| format!("exit:{code}"))
                    .unwrap_or_else(|| format!("signal:{}", status.signal().unwrap_or(0)));
                record(&launch.report, &result)?;
                return Ok(());
            }
        }
        record(&launch.report, "success")?;
        Ok(())
    })();
    if let Err(error) = &result {
        eprintln!("autostart_launch_failed: {error:#}");
        let _ = record(&launch.report, "failed");
    }
    result
}

#[cfg(test)]
#[path = "autostart_launch_tests.rs"]
pub mod component_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_lived_success_and_failure_report_without_restarting() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("output");
        let plan = Launch {
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf once >> output; pwd >> output".into(), // atomic-write: exempt read after run() waited for the shell
            ],
            directory: Some(dir.path().into()),
            dbus_name: None,
            report: dir.path().join("receipt"),
        };
        run(&plan, |_| panic!("not a D-Bus launch")).unwrap();
        assert_eq!(std::fs::read_to_string(&plan.report).unwrap(), "success");
        let text = std::fs::read_to_string(output).unwrap();
        assert_eq!(text.matches("once").count(), 1);
        assert!(text.contains(dir.path().to_str().unwrap()));
        let plan = Launch {
            command: vec!["/bin/sh".into(), "-c".into(), "exit 7".into()],
            ..plan
        };
        run(&plan, |_| unreachable!()).unwrap();
        assert_eq!(std::fs::read_to_string(&plan.report).unwrap(), "exit:7");
        let plan = Launch {
            command: vec!["/bin/sh".into(), "-c".into(), "kill -TERM $$".into()],
            ..plan
        };
        run(&plan, |_| unreachable!()).unwrap();
        assert_eq!(std::fs::read_to_string(&plan.report).unwrap(), "signal:15");
        let plan = Launch {
            command: vec!["/no/such/program".into()],
            ..plan
        };
        assert!(run(&plan, |_| unreachable!()).is_err());
        assert_eq!(std::fs::read_to_string(plan.report).unwrap(), "failed");
    }
}
