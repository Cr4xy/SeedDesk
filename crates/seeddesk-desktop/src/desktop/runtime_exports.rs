//! Service policy produces a private declaration; only the broker publishes it.
use super::desktop_grid;
use super::*;
use seeddesk_core::activation_exports::{ExportContents, ExportLaunch, RuntimeExport};
use seeddesk_core::desktop_protocol::MAX_DESKTOP_ACTIONS;

pub(super) const CATALOG: &str = "accepted-services";

pub(super) fn declare(launcher: &Path) -> Result<(PathBuf, Vec<RuntimeExport>)> {
    // SAFETY: getuid only reads this process's account identity.
    let uid = unsafe { libc::getuid() };
    let root = desktop_grid::session_runtime_root(uid);
    // Clear DIRTY only on actual declaration and before declare_at so concurrent kernel events
    // re-arm it.
    DIRTY.store(false, std::sync::atomic::Ordering::Release);
    declare_at(&root, uid, launcher)
}

fn declare_at(root: &Path, uid: u32, launcher: &Path) -> Result<(PathBuf, Vec<RuntimeExport>)> {
    anyhow::ensure!(launcher.is_absolute(), "runtime launcher must be absolute");
    let private = tempfile::tempdir()?;
    // Reuse service owners' policy and helper verification, entirely under a
    // candidate-private root. No active service file or executable link moves.
    let services =
        desktop_grid::prepare_session_bus(private.path(), uid, crate::portal_documents::publish)?;
    let publication = root.join(CATALOG);
    let mut exports = vec![RuntimeExport {
        path: "worker".into(),
        contents: ExportContents::Executable,
    }];
    exports.push(RuntimeExport {
        path: crate::dynamic_launcher::invocation::EXPORT_RECIPE.into(),
        contents: ExportContents::Launch(ExportLaunch {
            executable: "worker".into(),
            arguments: vec![crate::dynamic_launcher::invocation::ARGUMENT.into()],
            forward_arguments: true,
        }),
    });
    let mut entries = fs::read_dir(&services)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid service name"))?;
        let contents = fs::read_to_string(entry.path())?;
        let mut stated = String::new();
        for line in contents.lines() {
            if let Some(command) = line.strip_prefix("Exec=") {
                let mut words = command.split_whitespace();
                let program = Path::new(words.next().context("empty service command")?);
                if program.parent() == Some(private.path()) {
                    let alias = program
                        .file_name()
                        .and_then(|name| name.to_str())
                        .context("invalid helper alias")?;
                    if !exports.iter().any(|entry| entry.path == alias) {
                        exports.push(RuntimeExport {
                            path: alias.to_owned(),
                            contents: ExportContents::Link {
                                target: "worker".into(),
                            },
                        });
                    }
                    let recipe = format!(
                        "launches/{}",
                        program
                            .file_name()
                            .and_then(|name| name.to_str())
                            .context("invalid helper name")?
                    );
                    // A name may have two activation modes (portal/inhibition).
                    let recipe = format!("{recipe}-{}", name.trim_end_matches(".service"));
                    exports.push(RuntimeExport {
                        path: recipe.clone(),
                        contents: ExportContents::Launch(ExportLaunch {
                            executable: "worker".into(),
                            arguments: words.map(str::to_owned).collect(),
                            forward_arguments: false,
                        }),
                    });
                    let command = format!(
                        "{} {} {} {}",
                        launcher.display(),
                        seeddesk_core::activation_exports::EXEC_ARGUMENT,
                        publication.display(),
                        recipe
                    );
                    anyhow::ensure!(
                        command.split_whitespace().count() == 4,
                        "runtime activation paths contain whitespace"
                    );
                    stated.push_str(&format!("Exec={command}\n"));
                    continue;
                }
            }
            stated.push_str(line);
            stated.push('\n');
        }
        exports.push(RuntimeExport {
            path: format!("services/{name}"),
            contents: ExportContents::File {
                bytes: stated.into_bytes(),
            },
        });
    }
    // Published bus configs must rewrite the candidate-private root to the published catalog and
    // session bus folder, matching desktop_grid::session_bus_literal_arguments.
    for name in [SESSION_BUS_CONFIGURATION, SANDBOX_BUS_CONFIGURATION] {
        let configuration = fs::read_to_string(private.path().join(name))?
            .replace(
                &services.display().to_string(),
                &publication.join("services").display().to_string(),
            )
            .replace(
                &private
                    .path()
                    .join(SESSION_BUS_DIRECTORY)
                    .display()
                    .to_string(),
                &root.join(SESSION_BUS_DIRECTORY).display().to_string(),
            );
        exports.push(RuntimeExport {
            path: name.into(),
            contents: ExportContents::File {
                bytes: configuration.into_bytes(),
            },
        });
    }
    exports.push(RuntimeExport {
        path: "notification-host".into(),
        contents: ExportContents::Link {
            target: crate::notifications::host_socket(root),
        },
    });
    seeddesk_core::activation_exports::validate_exports(&exports)?;
    Ok((publication, exports))
}

#[cfg(test)]
#[path = "runtime_exports_tests.rs"]
mod tests;

static DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn refresh_if_needed(action: DesktopAction) -> DesktopAction {
    refresh(action, &DIRTY)
}

fn refresh(action: DesktopAction, dirty: &std::sync::atomic::AtomicBool) -> DesktopAction {
    use std::sync::atomic::Ordering;
    if !dirty.load(Ordering::Acquire) {
        return action;
    }
    let mut actions = match action {
        DesktopAction::Batch { actions } if actions.len() < MAX_DESKTOP_ACTIONS => actions,
        action @ DesktopAction::Batch { .. } => return action,
        DesktopAction::None => Vec::new(),
        action => vec![action],
    };
    actions.push(DesktopAction::RefreshRuntimeExports);
    DesktopAction::Batch { actions }
}

pub(super) fn watch_login_bus(uid: u32) {
    // Unit tests inject state; only the real generation observes its session.
    #[cfg(not(test))]
    if let Err(error) = start_login_bus_watch(uid) {
        eprintln!("login_bus_watch_unavailable error={error:#}");
    }
    #[cfg(test)]
    let _ = uid;
}

#[cfg(not(test))]
fn start_login_bus_watch(uid: u32) -> Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::Ordering;
    let root = PathBuf::from(format!("/run/user/{uid}"));
    let name = std::ffi::CString::new(root.as_os_str().as_encoded_bytes())?;
    // SAFETY: inotify_init1 returns a newly owned descriptor or an error.
    let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    anyhow::ensure!(
        raw >= 0,
        "create login bus watch: {}",
        std::io::Error::last_os_error()
    );
    let descriptor = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: descriptor and terminated name remain valid for this syscall.
    let watch = unsafe {
        libc::inotify_add_watch(
            descriptor.as_raw_fd(),
            name.as_ptr(),
            libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO,
        )
    };
    anyhow::ensure!(
        watch >= 0,
        "watch login bus directory: {}",
        std::io::Error::last_os_error()
    );
    let bus = root.join("bus");
    let mut available = bus.exists();
    std::thread::Builder::new()
        .name("login-bus-availability".into())
        .spawn(move || {
            let mut events = [0u8; 4096];
            loop {
                // SAFETY: the thread owns this descriptor and the writable buffer.
                let read = unsafe {
                    libc::read(
                        descriptor.as_raw_fd(),
                        events.as_mut_ptr().cast(),
                        events.len(),
                    )
                };
                if read < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {
                    continue;
                }
                if read <= 0 {
                    break;
                }
                let current = bus.exists();
                if current != available {
                    available = current;
                    DIRTY.store(true, Ordering::Release);
                }
            }
        })?;
    Ok(())
}
