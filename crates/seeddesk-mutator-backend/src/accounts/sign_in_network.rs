//! The network a provider's sign-in program runs in: a network namespace of
//! its own, whose loopback is up and shared with no other program, and which
//! reaches the internet only through a host egress proxy that lives for that
//! one sign-in.
//!
//! The provider's CLI listens on its loopback for the browser's answer while
//! a person signs in. On the computer's shared loopback any other account
//! could reach that listener; in a namespace of its own nobody but the
//! sign-in can answer or disturb it. SeedDesk never completes a sign-in
//! through that listener: the person always pastes the code.
//!
//! Rules later code keeps:
//! - Every provider sign-in program starts through [`SignInNetwork`]. The
//!   cheaper `isolated_auxiliary_command` keeps the host's network, so its
//!   loopback would be shared again.
//! - The proxy guard is dropped after the sign-in's process tree is ended,
//!   on the sign-in's own worker thread and never the window's: dropping it
//!   joins its workers, and a worker in the middle of a connection or a name
//!   lookup first finishes that step.
//! - A sign-in ignores a proxy set in the session's environment: the bridge
//!   replaces every proxy variable. A later change that needs one adds it to
//!   the host egress proxy, not to the program's environment.
//! - The bridge's command line and proxy variables are the ones Quarantine
//!   chats use ([`crate::egress_proxy::EGRESS_BRIDGE_ARGUMENT`]).

use crate::SandboxCommand;
use anyhow::{ensure, Context, Result};
use seeddesk_core::egress_proxy::{
    DomainEgressPolicy, EgressCoreEvent, EgressDecision, EgressEventCallback, HostEgressServer,
};
use seeddesk_core::spawner::{ChildValue, Slot, SlotRange};
use std::{
    fs,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

const BUBBLEWRAP: &str = "/usr/bin/bwrap";
const EGRESS_SOCKET: &str = "egress.sock";
/// The empty file the running Mutator image is bound over, read-only.
const BRIDGE_PROGRAM: &str = "mutator";

/// One sign-in's private folder and the host egress proxy listening in it.
/// The proxy stops, and the folder goes, when this is dropped.
pub(super) struct SignInNetwork {
    // Declared first, so it is stopped before its folder is removed.
    _server: HostEgressServer,
    folder: tempfile::TempDir,
}

impl SignInNetwork {
    /// Starts a private host egress proxy admitting any public host/port while blocking localhost,
    /// local networks, and IP literals (DomainEgressPolicy::any_public_host). The provider CLI is
    /// trusted; this only guards its loopback listener.
    pub(super) fn start() -> Result<Self> {
        let folder = Self::private_folder()?;
        let server = HostEgressServer::start(
            &folder.path().join(EGRESS_SOCKET),
            DomainEgressPolicy::any_public_host(),
            Some(refusal_diagnostics()),
        )
        .context("start the sign-in's network proxy")?;
        Ok(Self {
            _server: server,
            folder,
        })
    }

    #[cfg(test)]
    fn with_test_upstream(upstream: std::net::SocketAddr) -> Result<Self> {
        let folder = Self::private_folder()?;
        let server = HostEgressServer::start_with_fixed_upstream(
            &folder.path().join(EGRESS_SOCKET),
            DomainEgressPolicy::any_public_host(),
            upstream,
            Some(refusal_diagnostics()),
        )?;
        Ok(Self {
            _server: server,
            folder,
        })
    }

    fn private_folder() -> Result<tempfile::TempDir> {
        let folder = tempfile::Builder::new()
            .prefix("seeddesk-sign-in-")
            .tempdir()
            .context("create the sign-in's private folder")?;
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o700))?;
        // The mount point of the read-only bind of the running image: an
        // empty file of a folder nobody else can write in.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(folder.path().join(BRIDGE_PROGRAM))
            .context("create the sign-in's bridge mount point")?;
        Ok(folder)
    }

    /// Uses bwrap because unshare --net leaves loopback down, preventing bridge access.
    pub(super) fn command(&self, provider: &Command) -> Result<SandboxCommand> {
        let bwrap = Path::new(BUBBLEWRAP);
        crate::require_trusted_sandbox_executable(bwrap)?;
        let mut command = seeddesk_core::sandbox::namespace_command(bwrap);
        command.args([
            "--die-with-parent",
            "--new-session",
            "--unshare-pid",
            "--unshare-net",
            "--cap-drop",
            "ALL",
            "--dev-bind",
            "/",
            "/",
            "--proc",
            "/proc",
        ]);
        let mut inherited = Vec::new();
        if let Some(&lease) = crate::workspace::auxiliary_lease_descriptors(&[]).first() {
            ensure!(
                lease >= 3,
                "the chat host's lease uses a reserved descriptor"
            );
            // Bubblewrap holds the chat host's lease until the whole sandbox
            // is gone, as every chat sandbox does.
            command
                .arg("--sync-fd")
                .arg(ChildValue::number(Slot::BWRAP_SYNC).render());
            inherited.push((lease, Slot::BWRAP_SYNC));
        }
        let bridge = self.folder.path().join(BRIDGE_PROGRAM);
        let image = crate::gate::pinned_client_descriptors()?[0];
        let image_slot = SlotRange::BOUND_FILES.slot(0)?;
        command
            .arg("--ro-bind-fd")
            .arg(ChildValue::number(image_slot).render())
            .arg(&bridge);
        inherited.push((image, image_slot));
        if let Some(directory) = provider.get_current_dir() {
            command.arg("--chdir").arg(directory);
            command.current_dir(directory);
        }
        command.arg("--");
        self.bridge_arguments(&mut command, &bridge, provider);
        for (name, value) in provider.get_envs() {
            match value {
                Some(value) => {
                    command.env(name, value);
                }
                None => {
                    command.env_remove(name);
                }
            }
        }
        let mut sandbox = SandboxCommand::from(command);
        for (descriptor, slot) in inherited {
            sandbox.inherit(descriptor, slot);
        }
        Ok(sandbox)
    }

    fn socket(&self) -> PathBuf {
        self.folder.path().join(EGRESS_SOCKET)
    }

    #[cfg(not(test))]
    fn bridge_arguments(&self, command: &mut Command, bridge: &Path, provider: &Command) {
        command
            .arg(bridge)
            .arg(crate::egress_proxy::EGRESS_BRIDGE_ARGUMENT)
            .arg(self.socket())
            .arg("--")
            .arg(provider.get_program())
            .args(provider.get_args());
    }

    /// Under cfg(test), binds the test executable to run tests::sign_in_bridge_test_role instead of
    /// the real bridge. Applied to every test command because sign-in builds commands on a worker
    /// thread unreachable by per-test flags.
    #[cfg(test)]
    fn bridge_arguments(&self, command: &mut Command, bridge: &Path, provider: &Command) {
        let role = std::any::type_name_of_val(&tests::sign_in_bridge_test_role);
        let role = role.split_once("::").map_or(role, |(_, path)| path);
        let mut arguments = vec![
            self.socket().to_string_lossy().into_owned(),
            "--".to_owned(),
            provider.get_program().to_string_lossy().into_owned(),
        ];
        arguments.extend(
            provider
                .get_args()
                .map(|argument| argument.to_string_lossy().into_owned()),
        );
        // Libtest writes its banner to standard output, which the sign-in
        // reads; the role puts the real one back before the bridge starts.
        command
            .arg("/bin/sh")
            .arg("-c")
            .arg(format!(
                "exec 3>&1 >/dev/null; exec \"$0\" --exact {role} --nocapture --test-threads=1"
            ))
            .arg(bridge)
            .env(
                tests::TEST_BRIDGE_ARGUMENTS_ENV,
                serde_json::to_string(&arguments).expect("bridge arguments are text"),
            );
    }
}

fn refusal_diagnostics() -> EgressEventCallback {
    Arc::new(|event: EgressCoreEvent| {
        if let EgressDecision::DenyAndAlarm { reason } = &event.decision {
            let text = |value: &str| serde_json::to_string(value).unwrap_or_default();
            let _ = crate::diagnostic_line(format!(
                "mutator_sign_in_egress_refused method={} target={} reason={}\n",
                text(&event.method),
                text(&event.target),
                text(reason),
            ));
        }
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::{Read, Write};

    pub(super) const TEST_BRIDGE_ARGUMENTS_ENV: &str = "SEEDDESK_TEST_SIGN_IN_BRIDGE_ARGS";

    /// The egress bridge, run by the test executable bound inside a sign-in's
    /// sandbox. Run as an ordinary test, it checks that the bridge refuses to
    /// start without arguments.
    #[test]
    pub(super) fn sign_in_bridge_test_role() {
        if let Some(raw) = std::env::var_os(TEST_BRIDGE_ARGUMENTS_ENV) {
            let arguments: Vec<String> = serde_json::from_str(&raw.to_string_lossy()).unwrap();
            std::env::remove_var(TEST_BRIDGE_ARGUMENTS_ENV);
            // SAFETY: the invoking `/bin/sh` duplicated the sign-in's standard
            // output onto descriptor 3 before sending libtest's to /dev/null.
            unsafe {
                libc::dup2(3, 1);
                libc::close(3);
            }
            std::process::exit(crate::egress_proxy::run_bridge_cli(&arguments));
        }
        assert_ne!(
            crate::egress_proxy::run_bridge_cli(&[]),
            0,
            "the egress bridge must refuse to start without arguments"
        );
    }

    /// Verifies a program in the sign-in namespace reaches the bridge on its own 127.0.0.1
    /// (loopback is up) and tunnels through the host proxy to the test's upstream.
    #[test]
    fn a_sign_in_tunnels_through_its_bridge_to_the_proxys_upstream() {
        let upstream = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = upstream.local_addr().unwrap();
        let answering = std::thread::spawn(move || {
            let (mut connection, _) = upstream.accept().unwrap();
            let mut asked = [0_u8; 4];
            connection.read_exact(&mut asked).unwrap();
            connection.write_all(b"answer:").unwrap();
            connection.write_all(&asked).unwrap();
        });
        let network = SignInNetwork::with_test_upstream(address).unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let program = temporary.path().join("tunnel");
        seeddesk_test_seal::descriptors::write_executable(
            &program,
            br#"#!/usr/bin/python3
import os, socket, sys, urllib.parse
proxy = urllib.parse.urlsplit(os.environ['HTTPS_PROXY'])
connection = socket.create_connection((proxy.hostname, proxy.port))
connection.sendall(b'CONNECT sign-in.example.com:443 HTTP/1.1\r\nHost: sign-in.example.com:443\r\n\r\n')
header = b''
while b'\r\n\r\n' not in header:
    chunk = connection.recv(1)
    if not chunk:
        sys.exit('the proxy closed the tunnel: ' + header.decode(errors='replace'))
    header += chunk
if b' 200 ' not in header.split(b'\r\n')[0]:
    sys.exit('the proxy refused the tunnel: ' + header.decode(errors='replace'))
connection.sendall(b'ping')
answer = b''
while len(answer) < len(b'answer:ping'):
    chunk = connection.recv(64)
    if not chunk:
        break
    answer += chunk
sys.stdout.write(answer.decode())
"#,
        )
        .unwrap();
        let output = network
            .command(&Command::new(&program))
            .unwrap()
            .supervised_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "answer:ping");
        answering.join().unwrap();
    }
}
