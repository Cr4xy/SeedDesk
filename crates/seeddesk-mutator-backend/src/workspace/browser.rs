//! Human inspection of a chat's ordinary command sandbox.

use super::model::ChatWorkspace;
use super::sandbox::{open_shared_fonts_directory, SandboxApplication};
use crate::{wait_observed_child, BuildBrokerAccess};
use anyhow::{bail, Context, Result};
use seeddesk_core::desktop_service::{
    self, ApplicationExecutableReply, ApplicationExecutableRequest, APPLICATION_EXECUTABLE_SERVICE,
    APPLICATION_EXECUTABLE_VERSION,
};
use std::{
    os::fd::{AsFd, AsRawFd},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};

impl ChatWorkspace {
    pub fn browse_as_agent(&self, chat_id: u64, access: &BuildBrokerAccess) -> Result<()> {
        let request = serde_json::to_vec(&ApplicationExecutableRequest {
            service: APPLICATION_EXECUTABLE_SERVICE.to_owned(),
            version: APPLICATION_EXECUTABLE_VERSION,
            application: "file-explorer".to_owned(),
        })?;
        let answer = desktop_service::call_with_descriptor(
            &desktop_service::socket_path(unsafe { libc::getuid() }),
            &request,
            crate::host_pressure::dilated(Duration::from_secs(5)),
        )
        .context("ask SeedDesk for its installed File Explorer")?;
        match serde_json::from_slice::<ApplicationExecutableReply>(&answer.body)? {
            ApplicationExecutableReply::Ready { version: APPLICATION_EXECUTABLE_VERSION } => {}
            ApplicationExecutableReply::Unavailable { reason, .. } => bail!("{reason}"),
            _ => bail!("Mutator and SeedDesk do not agree about browsing as an agent. Restart SeedDesk, then try again."),
        }
        let executable = answer
            .descriptor
            .context("SeedDesk sent no File Explorer executable")?;
        let display =
            std::env::var_os("WAYLAND_DISPLAY").context("No Wayland display is available.")?;
        let display = PathBuf::from(display);
        let display = if display.is_absolute() {
            display
        } else {
            PathBuf::from(
                std::env::var_os("XDG_RUNTIME_DIR")
                    .context("No desktop runtime directory is available.")?,
            )
            .join(display)
        };
        let wayland = seeddesk_core::unix_socket::connect_with_timeout(
            &display,
            crate::host_pressure::dilated(Duration::from_secs(5)),
        )
        .context("connect File Explorer to the desktop")?;
        let fonts = open_shared_fonts_directory()
            .context("open SeedDesk shared font directory for File Explorer")?;
        let mut command = self.sandboxed_application_command(
            SandboxApplication {
                executable: executable.as_raw_fd(),
                wayland: wayland.as_raw_fd(),
                fonts: fonts.as_ref().map(AsFd::as_fd),
            },
            &[],
            chat_id,
            access,
        )?;
        command
            // File Explorer titles the window by this variable and makes itself non-dumpable when it sees it
            // (seeddesk_app_file_browser::agent_view::CHAT_ENVIRONMENT); keep both names the same.
            .env("SEEDDESK_AGENT_VIEW_CHAT", chat_id.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .process_group(0);
        let (sender, receiver) = crate::events::mpsc::sync_channel::<std::process::Child>(1);
        // The child is owned by this host, and Bubblewrap's parent-death fence
        // also closes it on host retirement. Reaping is independent of agent
        // turns and never runs another provider.
        std::thread::Builder::new()
            .name("mutator-agent-browser".to_owned())
            .spawn(move || {
                let Ok(mut child) = receiver.recv() else {
                    return;
                };
                if let Err(error) = wait_observed_child(&mut child) {
                    let _ = crate::diagnostic_line(format!(
                        "mutator_agent_browser_reap_failed error={error:?}\n"
                    ));
                }
            })
            .context("watch the sandboxed File Explorer")?;
        let child = command
            .spawn_supervised()
            .context("start File Explorer in this chat's sandbox")?;
        if let Err(error) = sender.send(child) {
            let mut child = error.0;
            crate::terminate_process_tree(&mut child);
            bail!("The File Explorer watcher stopped before it could take the window.");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::net::UnixStream;

    #[test]
    fn browsing_keeps_agent_filesystem_permissions_and_inherits_only_its_display() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 101).unwrap();
        let sibling = ChatWorkspace::create(&repository, 102).unwrap();
        let broker = ChatBuildBroker::start(&workspace, 101).unwrap();
        let shell = std::fs::File::open("/bin/sh").unwrap();
        let (display, mut server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // Both commands execute the same probe, including an actual write.
        // The display descriptor is the browser's one additional capability.
        let probe = r#"import os,sys
from pathlib import Path
print(os.getcwd())
for path in sys.argv[1:]:
    print(os.path.isdir(path),os.access(path,os.W_OK))
p = Path('browser-probe')
t = p.with_name(p.name + '.new')
t.write_text('workspace is writable')
t.replace(p)
if os.environ.get('BROWSER_PROBE_DISPLAY'):
    os.write(int(os.environ['WAYLAND_SOCKET']),b'connected at '+os.environ['WAYLAND_SOCKET'].encode())
"#;
        let arguments = vec![
            "-c".to_owned(),
            "exec /usr/bin/python3 -c \"$1\" \"$2\" \"$3\"".to_owned(),
            "browser-probe".to_owned(),
            probe.to_owned(),
            repository.to_str().unwrap().to_owned(),
            sibling.directory.to_str().unwrap().to_owned(),
        ];
        let agent = workspace
            .sandboxed_agent_command(
                Path::new("/bin/sh"),
                &arguments,
                101,
                AgentModel::CodexSol,
                broker.access(),
                None,
            )
            .unwrap()
            .output()
            .unwrap();
        assert!(
            agent.status.success(),
            "{}",
            String::from_utf8_lossy(&agent.stderr)
        );
        let mut browser = workspace
            .sandboxed_application_command(
                SandboxApplication {
                    executable: shell.as_raw_fd(),
                    wayland: display.as_raw_fd(),
                    fonts: None,
                },
                &arguments,
                101,
                broker.access(),
            )
            .unwrap();
        browser.env("BROWSER_PROBE_DISPLAY", "1");
        let output = browser.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, agent.stdout);
        let observed = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            observed.lines().skip(1).collect::<Vec<_>>(),
            ["True False", "True False"]
        );
        let expected = format!(
            "connected at {}",
            seeddesk_core::spawner::Slot::WAYLAND_CONNECTION.number()
        );
        let mut bytes = vec![0; expected.len()];
        server.read_exact(&mut bytes).unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), expected);
        assert_eq!(
            std::fs::read(workspace.directory.join("browser-probe")).unwrap(),
            b"workspace is writable"
        );
    }

    #[test]
    fn browsing_binds_shared_fonts_read_only_without_exposing_runtime_path() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 103).unwrap();
        let broker = ChatBuildBroker::start(&workspace, 103).unwrap();
        let shell = std::fs::File::open("/bin/sh").unwrap();
        let (display, _server) = UnixStream::pair().unwrap();
        let fonts_dir = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(fonts_dir.path().join("cjk.otf"), b"fixture-font-bytes")
            .unwrap();
        let fonts = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY)
            .open(fonts_dir.path())
            .unwrap();
        let probe = r#"import os
from pathlib import Path
font_dir = Path(os.environ['SEEDDESK_FONT_DIRECTORY'])
print(font_dir.as_posix())
print((font_dir / 'cjk.otf').read_text())
print(os.access(font_dir, os.W_OK))
"#;
        let arguments = vec![
            "-c".to_owned(),
            "exec /usr/bin/python3 -c \"$1\"".to_owned(),
            "font-probe".to_owned(),
            probe.to_owned(),
        ];
        let output = workspace
            .sandboxed_application_command(
                SandboxApplication {
                    executable: shell.as_raw_fd(),
                    wayland: display.as_raw_fd(),
                    fonts: Some(fonts.as_fd()),
                },
                &arguments,
                103,
                broker.access(),
            )
            .unwrap()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let lines = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<_> = lines.lines().collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(
            lines[0],
            crate::workspace::sandbox::SANDBOX_SHARED_FONTS_PATH
        );
        assert_ne!(
            lines[0],
            fonts_dir.path().to_str().unwrap(),
            "host font directory path must not leak into sandbox"
        );
        assert_eq!(lines[1], "fixture-font-bytes");
        assert_eq!(lines[2], "False");
    }
}
