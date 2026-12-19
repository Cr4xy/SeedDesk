//! Authenticate a connected broker endpoint without selecting another layout.
use super::{verify_entry, RuntimeEntry};
use crate::{locations::RuntimeLocations, runtime_installation};
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    path::{Component, Path},
};

const SOCKET_RECEIPT: &str = "socket-directory-v1.json";
const MAX_RECEIPT_BYTES: u64 = 4096;

/// The caller resolves its layout through from_host/from_session and supplies
/// its fixed socket name. Authenticate both that endpoint and the connected
/// kernel peer; neither the environment nor a failed check selects a fallback.
pub fn verify_broker_peer(
    layout: &RuntimeLocations,
    socket_name: &str,
    stream: &UnixStream,
) -> Result<()> {
    let uid = layout.uid();
    ensure!(uid != 0, "broker peer requires a nonroot account runtime");
    let name = Path::new(socket_name);
    ensure!(
        matches!(name.components().next(), Some(Component::Normal(_)))
            && name.components().count() == 1
            && name.file_name() == Some(name.as_os_str()),
        "broker socket must have one fixed name directly under its runtime directory"
    );
    let expected = layout.runtime_directory().join(name);
    ensure!(
        stream.peer_addr()?.as_pathname() == Some(expected.as_path()),
        "connected broker socket is outside its selected endpoint"
    );
    verify_peer_credentials(layout, stream)?;
    verify_entry(layout, layout.runtime_directory(), RuntimeEntry::Directory)?;
    let directory = runtime_installation::open_directory(layout.runtime_directory())?;
    verify_socket_receipt(layout, uid, &directory)?;
    let metadata =
        fs::symlink_metadata(runtime_installation::descriptor_path(&directory).join(name))?;
    ensure!(
        metadata.file_type().is_socket() && super::owner_matches(layout, metadata.uid()),
        "broker endpoint must be a real socket owned by its selected runtime owner"
    );
    Ok(())
}

fn verify_peer_credentials(layout: &RuntimeLocations, stream: &UnixStream) -> Result<()> {
    let uid = layout.uid();
    ensure!(uid != 0, "broker peer requires a nonroot account runtime");
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        // SAFETY: a live UnixStream and a complete ucred output buffer, with
        // its exact size. No numeric PID lookup or signalling follows this.
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut length,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("read broker peer credentials");
    }
    ensure!(
        length as usize == std::mem::size_of::<libc::ucred>(),
        "kernel returned invalid broker peer credentials"
    );
    ensure!(
        credentials.uid == uid,
        "connected broker peer UID does not match its selected runtime owner"
    );
    Ok(())
}

fn verify_socket_receipt(layout: &RuntimeLocations, uid: u32, directory: &File) -> Result<()> {
    let parent = runtime_installation::open_directory(layout.xdg_runtime_directory())?;
    let metadata = parent.metadata()?;
    ensure!(
        metadata.uid() == uid && metadata.mode() & 0o077 == 0,
        "account XDG runtime must be a private account-owned directory"
    );
    let path = layout.private_root().join(SOCKET_RECEIPT);
    verify_entry(layout, &path, RuntimeEntry::RegularFile)?;
    let root = runtime_installation::open_directory(layout.private_root())?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(runtime_installation::descriptor_path(&root).join(SOCKET_RECEIPT))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == uid
            && metadata.nlink() == 1
            && metadata.mode() & 0o022 == 0
            && metadata.len() <= MAX_RECEIPT_BYTES,
        "account socket receipt must be a protected account-owned regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_RECEIPT_BYTES,
        "account socket receipt grew while reading"
    );
    let recorded: (String, u64, u64) =
        serde_json::from_slice(&bytes).context("read account socket directory receipt")?;
    let metadata = directory.metadata()?;
    let current = (
        fs::read_to_string("/proc/sys/kernel/random/boot_id")?,
        metadata.dev(),
        metadata.ino(),
    );
    ensure!(
        recorded == current,
        "account socket directory does not match its receipt for this boot"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{
        fs::{symlink, PermissionsExt},
        net::UnixListener,
    };

    const NAME: &str = "broker.sock";

    fn connected(path: &Path) -> (UnixListener, UnixStream, UnixStream) {
        let listener = UnixListener::bind(path).unwrap();
        let client = UnixStream::connect(path).unwrap();
        let (server, _) = listener.accept().unwrap();
        (listener, client, server)
    }

    fn endpoint_checks(layout: &RuntimeLocations, outside: &Path) {
        let path = layout.runtime_directory().join(NAME);
        let (_listener, client, _server) = connected(&path);
        verify_broker_peer(layout, NAME, &client).unwrap();
        for name in [
            "",
            ".",
            "..",
            "../broker.sock",
            "/broker.sock",
            "broker.sock/",
        ] {
            assert!(
                verify_broker_peer(layout, name, &client).is_err(),
                "{name:?}"
            );
        }
        assert!(verify_broker_peer(layout, "other.sock", &client).is_err());
        let (_outside_listener, outside_client, _outside_server) = connected(outside);
        assert!(verify_broker_peer(layout, NAME, &outside_client).is_err());
        // Keep the original connection: its address still matches, so this
        // must reject the filesystem alias rather than only a wrong address.
        fs::remove_file(&path).unwrap();
        symlink(outside, &path).unwrap();
        let error = verify_broker_peer(layout, NAME, &client).unwrap_err();
        assert!(error.to_string().contains("real socket"), "{error:#}");
        fs::remove_file(&path).unwrap();
    }

    fn account() -> (tempfile::TempDir, RuntimeLocations) {
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
        runtime_installation::prepare_socket_directory(&layout).unwrap();
        // The publication fixture represents the explicit private mode the
        // account console launch sets, independent of the test runner's
        // umask. The verifier never chmods it.
        fs::set_permissions(
            layout.private_root().join(SOCKET_RECEIPT),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        (home, layout)
    }

    #[test]
    fn account_peers_require_the_recorded_endpoint_and_exact_uid() {
        seeddesk_test_seal::seal_test!();
        let (home, layout) = account();
        endpoint_checks(&layout, &home.path().join("outside.sock"));
        let (_listener, client, _server) = connected(&layout.runtime_directory().join(NAME));
        let wrong = RuntimeLocations::test_account(layout.uid() + 1, home.path());
        let error = verify_broker_peer(&wrong, NAME, &client).unwrap_err();
        assert!(error.to_string().contains("peer UID"), "{error:#}");
        assert_ne!(layout.uid(), 0);
        let error =
            verify_peer_credentials(&RuntimeLocations::test_account(0, home.path()), &client)
                .unwrap_err();
        assert!(
            error.to_string().contains("nonroot account runtime"),
            "{error:#}"
        );
    }

    #[test]
    fn account_peers_refuse_missing_writable_aliased_or_stale_receipts() {
        seeddesk_test_seal::seal_test!();
        let (home, layout) = account();
        let (_listener, client, _server) = connected(&layout.runtime_directory().join(NAME));
        let receipt = layout.private_root().join(SOCKET_RECEIPT);
        let original = fs::read(&receipt).unwrap();
        fs::set_permissions(&receipt, fs::Permissions::from_mode(0o660)).unwrap();
        assert!(verify_broker_peer(&layout, NAME, &client).is_err());
        fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).unwrap();
        verify_broker_peer(&layout, NAME, &client).unwrap();
        let mut stale: (String, u64, u64) = serde_json::from_slice(&original).unwrap();
        stale.0 = "another boot".into();
        seeddesk_atomic_file::write(&receipt, serde_json::to_vec(&stale).unwrap()).unwrap();
        fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).unwrap();
        let error = verify_broker_peer(&layout, NAME, &client).unwrap_err();
        assert!(
            error.to_string().contains("receipt for this boot"),
            "{error:#}"
        );
        stale = serde_json::from_slice(&original).unwrap();
        stale.2 += 1;
        seeddesk_atomic_file::write(&receipt, serde_json::to_vec(&stale).unwrap()).unwrap();
        fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).unwrap();
        let error = verify_broker_peer(&layout, NAME, &client).unwrap_err();
        assert!(
            error.to_string().contains("receipt for this boot"),
            "{error:#}"
        );
        fs::remove_file(&receipt).unwrap();
        assert!(verify_broker_peer(&layout, NAME, &client).is_err());
        let alias = home.path().join("aliased-receipt");
        seeddesk_atomic_file::write(&alias, &original).unwrap();
        symlink(&alias, &receipt).unwrap();
        assert!(verify_broker_peer(&layout, NAME, &client).is_err());
        fs::remove_file(&receipt).unwrap();
        seeddesk_atomic_file::write(&receipt, original).unwrap();
        fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).unwrap();
        verify_broker_peer(&layout, NAME, &client).unwrap();
        let retired = layout.xdg_runtime_directory().join("retired");
        fs::rename(layout.runtime_directory(), retired).unwrap();
        fs::create_dir(layout.runtime_directory()).unwrap();
        fs::set_permissions(
            layout.runtime_directory(),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let (_replacement, _replacement_client, _replacement_server) =
            connected(&layout.runtime_directory().join(NAME));
        assert!(verify_broker_peer(&layout, NAME, &client).is_err());
    }
}
