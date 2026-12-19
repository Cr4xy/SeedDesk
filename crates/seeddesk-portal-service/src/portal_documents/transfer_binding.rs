//! Connect only to the exact launch bus admitted by the broker. A pathname,
//! successful EXTERNAL handshake, or daemon-reported PID grants no authority.
use super::*;
use anyhow::ensure;
use seeddesk_core::desktop_protocol::TransferBusBinding;
use std::os::unix::fs::{FileTypeExt, MetadataExt};

pub struct BoundBus {
    expected: TransferBusBinding,
    process: OwnedFd,
    socket: fs::File,
    executable: fs::File,
}

fn socket_path(binding: &TransferBusBinding) -> PathBuf {
    PathBuf::from(OsString::from_vec(binding.socket.clone()))
}
fn matches_object(metadata: &fs::Metadata, device: u64, inode: u64) -> bool {
    metadata.dev() == device && metadata.ino() == inode
}
fn alive(process: &OwnedFd) -> Result<bool> {
    Ok(!seeddesk_wait::ready(
        process,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now,
    )?)
}

impl BoundBus {
    pub fn authenticate(
        connection: &mut Connection,
        expected: &TransferBusBinding,
    ) -> Result<Self> {
        expected.validate()?;
        let (pid, process) = connection.peer_process()?;
        ensure!(
            pid == expected.daemon.pid && alive(&process)?,
            "registered bus peer ended or changed"
        );
        let pin = |path: &Path| -> Result<fs::File> {
            Ok(fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
                .open(path)?)
        };
        let socket = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(socket_path(expected))?;
        let executable = pin(Path::new(&format!("/proc/{pid}/exe")))?;
        let proof = Self {
            expected: expected.clone(),
            process,
            socket,
            executable,
        };
        proof.revalidate(connection)?;
        let serial = connection.send(Message::call(
            crate::dbus::BUS_SERVICE,
            crate::dbus::BUS_PATH,
            crate::dbus::BUS_INTERFACE,
            "GetId",
        ))?;
        let reply = connection.await_reply(serial)?;
        ensure!(
            matches!(reply.body.as_slice(), [Value::Str(guid)] if guid == &expected.guid),
            "registered bus incarnation changed"
        );
        proof.revalidate(connection)?;
        Ok(proof)
    }

    pub fn revalidate(&self, connection: &Connection) -> Result<()> {
        let expected = &self.expected;
        let (pid, process) = connection.peer_process()?;
        ensure!(
            pid == expected.daemon.pid && alive(&self.process)? && alive(&process)?,
            "registered bus process ended or changed"
        );
        let root = PathBuf::from(format!("/proc/{pid}"));
        ensure!(
            seeddesk_core::process_facts::reference(&root, pid)? == Some(expected.daemon),
            "registered bus birth identity changed"
        );
        // Both real and effective identity must remain the registered session
        // user; a non-dumpable process's proc-directory owner is insufficient.
        let status = fs::read_to_string(root.join("status"))?;
        let uids = status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .context("registered bus has no kernel user identity")?
            .split_whitespace()
            .map(str::parse::<u32>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(
            uids.len() == 4 && uids.iter().all(|uid| *uid == expected.uid),
            "registered bus user changed"
        );
        for metadata in [self.executable.metadata()?, fs::metadata(root.join("exe"))?] {
            ensure!(
                metadata.is_file()
                    && matches_object(
                        &metadata,
                        expected.executable.device,
                        expected.executable.inode
                    ),
                "registered bus executable changed"
            );
        }
        ensure!(
            fs::read_link(root.join("exe"))? == Path::new(&expected.executable.path),
            "registered bus executable name changed"
        );
        for metadata in [
            self.socket.metadata()?,
            fs::symlink_metadata(socket_path(expected))?,
        ] {
            ensure!(
                metadata.file_type().is_socket()
                    && metadata.uid() == expected.uid
                    && matches_object(&metadata, expected.socket_device, expected.socket_inode),
                "registered bus endpoint changed"
            );
        }
        ensure!(
            seeddesk_core::process_facts::reference(&root, pid)? == Some(expected.daemon)
                && alive(&self.process)?,
            "registered bus ended during validation"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_registered_transfer_endpoint_refuses_a_different_kernel_peer_before_rpc() {
        let (stream, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut connection = Connection::from_peer(stream).unwrap();
        let expected = TransferBusBinding {
            socket: b"/fixture/never-used-bus".to_vec(),
            socket_device: 1,
            socket_inode: 1,
            daemon: seeddesk_core::process_facts::ProcessReference {
                pid: std::process::id().checked_add(1).unwrap(),
                start_ticks: 1,
            },
            executable: seeddesk_core::process_facts::ExecutableIdentity {
                device: 1,
                inode: 1,
                path: "/usr/bin/dbus-daemon".into(),
            },
            uid: 1000,
            guid: "0123456789abcdef0123456789abcdef".into(),
        };
        assert!(BoundBus::authenticate(&mut connection, &expected).is_err());
        assert!(
            !connection.wants_write(),
            "no identity/helper RPC may precede the actual peer proof"
        );
    }
}
