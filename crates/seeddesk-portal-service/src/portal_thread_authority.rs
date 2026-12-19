//! Concrete adapter from the original private-bus sender to broker proofs.
//! Construction is pure; the scoped realtime worker opens its lease lazily.

use crate::{
    portal_realtime::{self, Failure},
    service_identity::{AuthenticatedCaller, PendingCaller},
};
use seeddesk_core::{
    app_sandbox_launch::{self, SandboxLaunch},
    desktop_service::thread_authority as broker,
    service_principal::DelegatedProcessIdentity,
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
};

struct LiveCaller {
    original: AuthenticatedCaller,
    authority: broker::Authority,
}

pub struct Caller {
    original: PendingCaller,
    bus: PathBuf,
    socket: PathBuf,
    cancelled: Arc<AtomicBool>,
    authority: OnceLock<Result<LiveCaller, Failure>>,
}

impl Caller {
    /// `original` comes only from the holder's authenticated private daemon.
    /// The holder cancels this flag on sender/holder loss before completion.
    pub fn new(
        original: PendingCaller,
        bus: PathBuf,
        socket: PathBuf,
        cancelled: Arc<AtomicBool>,
    ) -> Self {
        Self {
            original,
            bus,
            socket,
            cancelled,
            authority: OnceLock::new(),
        }
    }

    fn authority(&self) -> Result<&broker::Authority, Failure> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Failure::not_allowed(
                "The original caller is no longer available.",
            ));
        }
        let live = self
            .authority
            .get_or_init(|| {
                // SAFETY: getuid reads only this helper's account identity.
                let uid = unsafe { libc::getuid() };
                let mut query = seeddesk_core::socket_end::EndOnDrop::new(
                    crate::dbus::Connection::open(&self.bus, uid).map_err(|_| {
                        Failure::unavailable("The private message bus is unavailable.")
                    })?,
                );
                let original = self.original.authenticate(&mut query).map_err(|_| {
                    Failure::not_allowed("The original caller could not be authenticated.")
                })?;
                if self.cancelled.load(Ordering::Acquire) {
                    return Err(Failure::not_allowed("The original caller has ended."));
                }
                let subject = thread_subject(original.process())?;
                let authority =
                    broker::Authority::connect(&self.socket, subject, self.cancelled.clone())
                        .map_err(failure)?;
                Ok(LiveCaller {
                    original,
                    authority,
                })
            })
            .as_ref()
            .map_err(Clone::clone)?;
        if live.original.unique_sender() != self.original.unique_sender() {
            return Err(Failure::not_allowed("The original caller has changed."));
        }
        live.original
            .revalidate()
            .map_err(|_| Failure::not_allowed("The original caller has ended."))?;
        Ok(&live.authority)
    }
}

/// Sandboxed apps call through a bus proxy in its own PID namespace while naming threads in the
/// sandbox's namespace (whose first process the launch holder recorded).
/// The broker still verifies every thread belongs to the launch and refuses unaccounted sandboxed
/// callers; other callers name their own threads.
fn thread_subject(sender: DelegatedProcessIdentity) -> Result<DelegatedProcessIdentity, Failure> {
    let launch = app_sandbox_launch::current()
        .map_err(|_| Failure::not_allowed("The sandboxed launch could not be read."))?;
    thread_subject_in(sender, launch.as_ref())
}

fn thread_subject_in(
    sender: DelegatedProcessIdentity,
    launch: Option<&SandboxLaunch>,
) -> Result<DelegatedProcessIdentity, Failure> {
    let Some(launch) = launch else {
        return Ok(sender);
    };
    match app_sandbox_launch::process_application_id(sender.pid) {
        Ok(None) => Ok(sender),
        Ok(Some(application_id)) if application_id == launch.application_id => {
            let process = launch
                .running_process()
                .map_err(|_| Failure::not_allowed("The sandboxed application has ended."))?;
            Ok(DelegatedProcessIdentity {
                pid: process.pid,
                start_ticks: process.start_ticks,
            })
        }
        _ => Err(Failure::not_allowed(
            "The caller is not this sandboxed launch's application.",
        )),
    }
}

impl portal_realtime::Principal for Caller {
    fn unique_sender(&self) -> &str {
        self.original.unique_sender()
    }
}

pub struct BrokerAuthority;

fn failure(error: broker::Failure) -> Failure {
    match error {
        broker::Failure::Denied => Failure::not_allowed("The caller's thread authority has ended."),
        broker::Failure::Unavailable => {
            Failure::unavailable("The caller's thread authority service is unavailable.")
        }
    }
}

impl portal_realtime::Authority<Caller> for BrokerAuthority {
    type Thread = broker::Thread;

    fn validate_sender(&self, principal: &Caller) -> Result<(), Failure> {
        principal.authority()?.validate_sender().map_err(failure)
    }

    fn resolve_thread(
        &self,
        principal: &Caller,
        process: u64,
        thread: u64,
    ) -> Result<Self::Thread, Failure> {
        principal
            .authority()?
            .resolve_thread(process, thread)
            .map_err(failure)
    }

    fn host_ids(&self, thread: &Self::Thread) -> (u32, u32) {
        thread.host_ids()
    }

    fn validate_thread(&self, principal: &Caller, thread: &Self::Thread) -> Result<(), Failure> {
        principal
            .authority()?
            .validate_thread(thread)
            .map_err(failure)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::{
        app_sandbox_launch::SandboxProcess, process_facts::ProcessReference, thread_facts,
    };
    use std::{
        io::{BufRead, BufReader},
        path::Path,
        process::{Child, Command, Stdio},
    };

    const APPLICATION: &str = "org.seeddesk.app.repo.notes_0a1b2c";

    /// One Bubblewrap sandbox with a process namespace of its own.
    struct Sandbox {
        child: Child,
        /// The sandbox's first process, as the launch's holder records it.
        first: SandboxProcess,
        /// The program inside, by its host process ID and its name inside.
        program: u32,
        name: u64,
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn only_child(pid: u32) -> u32 {
        let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap();
        let children = children.split_whitespace().collect::<Vec<_>>();
        assert_eq!(children.len(), 1, "{children:?}");
        children[0].parse().unwrap()
    }

    fn sandbox(identity: Option<&Path>) -> Sandbox {
        let helper = Path::new(seeddesk_core::sandbox::USER_NAMESPACE_EXEC);
        let mut command = if helper.is_file() {
            let mut command = Command::new(helper);
            command.arg("/usr/bin/bwrap");
            command
        } else {
            Command::new("/usr/bin/bwrap")
        };
        command.args([
            "--die-with-parent",
            "--unshare-user",
            "--unshare-pid",
            "--ro-bind",
            "/usr",
            "/usr",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
        ]);
        for alias in ["/bin", "/lib", "/lib64", "/sbin"] {
            if let Ok(target) = std::fs::read_link(alias) {
                command.arg("--symlink").arg(target).arg(alias);
            } else if Path::new(alias).is_dir() {
                command.args(["--ro-bind", alias, alias]);
            }
        }
        if let Some(identity) = identity {
            command.arg("--ro-bind").arg(identity).arg("/.flatpak-info");
        }
        command.args([
            "--",
            "/usr/bin/sh",
            "-c",
            "echo $$; exec /usr/bin/sleep infinity",
        ]);
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        // The program has printed its own name, so the sandbox stands.
        let first = only_child(child.id());
        let program = only_child(first);
        Sandbox {
            first: SandboxProcess::observe(first).unwrap(),
            program,
            name: line.trim().parse().unwrap(),
            child,
        }
    }

    fn identity(process: SandboxProcess) -> DelegatedProcessIdentity {
        DelegatedProcessIdentity {
            pid: process.pid,
            start_ticks: process.start_ticks,
        }
    }

    fn resolved(caller: SandboxProcess, process: u64, thread: u64) -> Option<(u32, u32)> {
        // SAFETY: getuid only reads this test's account identity.
        let uid = unsafe { libc::getuid() };
        let caller = thread_facts::capture_caller(
            Path::new("/proc"),
            uid,
            ProcessReference {
                pid: caller.pid,
                start_ticks: caller.start_ticks,
            },
        )
        .unwrap();
        thread_facts::resolve(Path::new("/proc"), uid, &caller, process, thread, |_| true)
            .ok()
            .map(|thread| thread.host_ids())
    }

    #[test]
    fn a_sandboxed_application_names_its_own_threads_and_no_other_process_s() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let info = directory.path().join("flatpak-info");
        seeddesk_atomic_file::write(&info, app_sandbox_launch::identity_text(APPLICATION)).unwrap();
        // The bus proxy carries the launch's identity in a namespace of its
        // own; the application runs in the sandbox the holder recorded.
        let proxy = sandbox(Some(&info));
        let application = sandbox(None);
        let launch = SandboxLaunch {
            directory: directory.path().to_owned(),
            application_id: APPLICATION.to_owned(),
            process: Some(application.first),
        };
        let subject = thread_subject_in(identity(proxy.first), Some(&launch)).unwrap();
        assert_eq!(subject, identity(application.first));

        assert_eq!(
            resolved(application.first, application.name, application.name),
            Some((application.program, application.program))
        );
        // Another process's thread, or a name nothing inside holds, is not.
        assert_eq!(resolved(application.first, application.name, 1), None);
        assert_eq!(
            resolved(
                application.first,
                application.name + 1,
                application.name + 1
            ),
            None
        );
        // Read in the proxy's namespace, the same name is never the application's.
        assert_ne!(
            resolved(proxy.first, application.name, application.name),
            Some((application.program, application.program))
        );

        // A caller outside every sandbox names its own threads; a sandboxed
        // caller of another identity, or before the program started, is refused.
        let own = identity(SandboxProcess::observe(std::process::id()).unwrap());
        assert_eq!(thread_subject_in(own, Some(&launch)).unwrap(), own);
        assert_eq!(thread_subject_in(own, None).unwrap(), own);
        let other = SandboxLaunch {
            application_id: "org.example.Other".to_owned(),
            ..launch.clone()
        };
        assert!(thread_subject_in(identity(proxy.first), Some(&other)).is_err());
        let unstarted = SandboxLaunch {
            process: None,
            ..launch
        };
        assert!(thread_subject_in(identity(proxy.first), Some(&unstarted)).is_err());
    }
}
