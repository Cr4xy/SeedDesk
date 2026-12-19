//! Private account restart trial: the holder waits for rollback before recovery.
use anyhow::{ensure, Result};
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

const NAME: &str = "restart-trial-v1.sock";
pub(crate) struct Trial {
    listener: UnixListener,
    path: PathBuf,
    previous: u64,
    failed: Option<UnixStream>,
}
impl Trial {
    pub(crate) fn open(directory: &Path, previous: u64) -> Result<Self> {
        let path = directory.join(NAME);
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            ensure!(
                metadata.uid() == unsafe { libc::geteuid() } && metadata.file_type().is_socket(),
                "foreign restart trial socket"
            );
            match UnixStream::connect(&path) {
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
                Err(error) => return Err(error.into()),
                Ok(_) => anyhow::bail!("another account restart trial is active"),
            }
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            previous,
            failed: None,
        })
    }
    pub(crate) fn failure(&mut self) -> Result<bool> {
        let (mut stream, _) = match self.listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        same_account(&stream)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        let mut token = [0; 8];
        stream.read_exact(&mut token)?;
        if u64::from_le_bytes(token) == self.previous {
            stream.write_all(b"N")?;
            return Ok(false);
        }
        self.failed = Some(stream);
        Ok(true)
    }
    pub(crate) fn restored(&mut self) -> Result<()> {
        if let Some(mut stream) = self.failed.take() {
            stream.write_all(b"R")?;
        }
        Ok(())
    }
    pub(crate) fn holder_waiting(&self) -> bool {
        self.failed.is_some()
    }
}
impl Drop for Trial {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
fn same_account(stream: &UnixStream) -> Result<()> {
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of_val(&peer) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut peer).cast(),
                &raw mut length,
            )
        } == 0
            && peer.uid == unsafe { libc::geteuid() },
        "foreign account restart trial"
    );
    Ok(())
}
/// Called after an unready replacement fails. Only a live controller can give
/// this failure its own budget; its death/timeout restores ordinary recovery.
pub(crate) fn restore(directory: &Path, token: u64) -> Result<bool> {
    let mut stream = match UnixStream::connect(directory.join(NAME)) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(false)
        }
        Err(error) => return Err(error.into()),
    };
    same_account(&stream)?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.write_all(&token.to_le_bytes())?;
    let mut answer = [0];
    stream.read_exact(&mut answer)?;
    Ok(answer == *b"R")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_replacement_waits_for_restore_without_spending_login_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let mut trial = Trial::open(directory.path(), 41).unwrap();
        // Queue a real holder message before accepting, avoiding any sleeps.
        let mut holder = UnixStream::connect(&trial.path).unwrap();
        holder.write_all(&42u64.to_le_bytes()).unwrap();
        assert!(trial.failure().unwrap());
        holder.set_nonblocking(true).unwrap();
        assert_eq!(
            holder.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        trial.restored().unwrap();
        holder.set_nonblocking(false).unwrap();
        let mut answer = [0];
        holder.read_exact(&mut answer).unwrap();
        assert_eq!(answer, *b"R");
        drop(trial);
        assert!(!directory.path().join(NAME).exists());
    }
    #[test]
    fn previous_broker_and_dead_controller_keep_ordinary_recovery() {
        let directory = tempfile::tempdir().unwrap();
        assert!(!restore(directory.path(), 42).unwrap());
        let mut trial = Trial::open(directory.path(), 41).unwrap();
        let mut holder = UnixStream::connect(&trial.path).unwrap();
        holder.write_all(&41u64.to_le_bytes()).unwrap();
        assert!(!trial.failure().unwrap());
        let mut answer = [0];
        holder.read_exact(&mut answer).unwrap();
        assert_eq!(answer, *b"N");
        let mut holder = UnixStream::connect(&trial.path).unwrap();
        holder.write_all(&42u64.to_le_bytes()).unwrap();
        assert!(trial.failure().unwrap());
        drop(trial);
        assert_eq!(holder.read(&mut answer).unwrap(), 0);
    }
    #[test]
    fn killed_old_broker_during_slow_stop_does_not_roll_back_an_unstarted_candidate() {
        let directory = tempfile::tempdir().unwrap();
        let original = seeddesk::session_supervisor::BrokerState {
            token: 41,
            pid: 123,
            ready: true,
            restart_pid: 0,
            restart_nonce: 0,
        };
        let mut trial = Trial::open(directory.path(), original.token).unwrap();
        // Restart's stop deadline killed the old process, and the supervisor
        // cleared its registration before it reports the exit.
        let reported = crate::session::account::restart_trial_exit_token(original.token);
        assert_eq!(reported, original.token);
        let mut holder = UnixStream::connect(&trial.path).unwrap();
        holder.write_all(&reported.to_le_bytes()).unwrap();
        assert!(!trial.failure().unwrap());
        assert!(!trial.holder_waiting());
        let mut answer = [0];
        holder.read_exact(&mut answer).unwrap();
        assert_eq!(answer, *b"N");
        // A subsequently started replacement has its own retained identity and
        // still requests rollback if startup fails.
        let mut replacement = UnixStream::connect(&trial.path).unwrap();
        let reported = crate::session::account::restart_trial_exit_token(42);
        assert_eq!(reported, 42);
        replacement.write_all(&reported.to_le_bytes()).unwrap();
        assert!(trial.failure().unwrap());
        trial.restored().unwrap();
        replacement.read_exact(&mut answer).unwrap();
        assert_eq!(answer, *b"R");
    }
    #[test]
    fn only_an_abandoned_owned_socket_can_be_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(NAME);
        seeddesk_atomic_file::write(&path, b"keep").unwrap();
        assert!(Trial::open(directory.path(), 41).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        fs::remove_file(&path).unwrap();
        let abandoned = UnixListener::bind(&path).unwrap();
        drop(abandoned);
        let trial = Trial::open(directory.path(), 41).unwrap();
        assert!(Trial::open(directory.path(), 41).is_err());
        drop(trial);
    }
}
