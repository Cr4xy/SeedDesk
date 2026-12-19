//! Private PulseAudio/PipeWire test server so tests never alter the host server's volume.
//! Exposes outputs `am_one` (`First_Output`), `am_two` (`Second_Output`), and non-monitor input
//! `am_mic` (listening to `am_one`'s monitor).
use super::connection::real_now;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const PRIVATE_SERVER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/private_pulse_server.py"
));

/// Startup and reply wait timeout (90 s), sized far above idle latency so loaded machines finish
/// without flaking.
pub const PATIENCE: Duration = Duration::from_secs(90);

/// One private sound server, torn down with the test that started it.
pub struct PrivateServer {
    child: Child,
    directory: PathBuf,
    socket: PathBuf,
    expected_package: String,
}

impl PrivateServer {
    /// Socket lives directly under temp dir to stay within the Unix socket path (~108 byte) limit.
    #[must_use]
    pub fn start() -> Self {
        let directory = private_directory();
        std::fs::create_dir_all(directory.join("home")).expect("a scratch directory");
        std::fs::create_dir_all(directory.join("runtime")).expect("a scratch directory");
        let socket = directory.join("s");
        let facts = directory.join("fixture-facts");
        let notify = directory.join("notify");
        let notifications = UnixDatagram::bind(&notify).expect("a private readiness socket");
        notifications
            .set_nonblocking(true)
            .expect("a nonblocking readiness socket");
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt the child fills this live stderr log; failure reads never treat it as a published state
        let errors = std::fs::File::create(directory.join("stderr"))
            .expect("a private sound-server diagnostic log");
        let child = Command::new("/usr/bin/python3")
            .args(["-c", PRIVATE_SERVER, "--supervise"])
            .args([
                "-n",
                "--daemonize=no",
                "--fail=1",
                "--exit-idle-time=-1",
                "--disallow-exit",
                "--log-level=error",
            ])
            .arg(format!(
                "--load=module-native-protocol-unix socket={}",
                socket.display()
            ))
            .arg(
                "--load=module-null-sink sink_name=am_one \
                 sink_properties=device.description=First_Output",
            )
            .arg(
                "--load=module-null-sink sink_name=am_two \
                 sink_properties=device.description=Second_Output",
            )
            .arg("--load=module-virtual-source source_name=am_mic master=am_one.monitor")
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", directory.join("home"))
            .env("XDG_RUNTIME_DIR", directory.join("runtime"))
            .env("LANG", "C.UTF-8")
            .env("SEEDDESK_PRIVATE_AUDIO_FACTS", &facts)
            .env("NOTIFY_SOCKET", &notify)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(errors)
            .spawn()
            .expect("start the installed private sound server");
        let mut server = Self {
            child,
            directory,
            socket,
            expected_package: String::new(),
        };
        server.await_listening(&notifications);
        let facts = std::fs::read_to_string(facts).expect("the selected server's fixture facts");
        let lines = facts.lines().collect::<Vec<_>>();
        assert!(
            matches!(lines.as_slice(), ["pulse", "empty", "pulseaudio"])
                || matches!(lines.as_slice(), ["pipewire", "exact-zero", package]
                    if package.starts_with("PulseAudio (on PipeWire ") && package.ends_with(')')),
            "invalid private sound server fixture facts"
        );
        server.expected_package = lines[2].to_owned();
        server
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    #[must_use]
    pub fn expected_package(&self) -> &str {
        &self.expected_package
    }

    /// A bounded failure observation from this fixture's own server and
    /// policy helpers. It contains no output from the person's sound server.
    #[must_use]
    pub fn diagnostic_tail(&self) -> String {
        use std::io::{Read, Seek, SeekFrom};
        fn read(path: &Path) -> std::io::Result<String> {
            const LIMIT: u64 = 8 * 1024;
            let mut file = std::fs::File::open(path)?;
            let start = file.metadata()?.len().saturating_sub(LIMIT);
            file.seek(SeekFrom::Start(start))?;
            let mut bytes = Vec::new();
            file.take(LIMIT).read_to_end(&mut bytes)?;
            Ok(format!(
                "{}{}",
                if start > 0 {
                    "[earlier output omitted]\n"
                } else {
                    ""
                },
                String::from_utf8_lossy(&bytes)
            ))
        }
        read(&self.directory.join("stderr"))
            .unwrap_or_else(|error| format!("private sound-server diagnostic unavailable: {error}"))
    }

    /// Waits for readiness notification too; socket existence alone does not prove server policy is
    /// ready.
    fn await_listening(&mut self, notifications: &UnixDatagram) {
        let deadline = real_now() + PATIENCE;
        let created = crate::wait::Changes::of(
            self.socket
                .parent()
                .expect("the socket is in the scratch directory"),
        )
        .expect("watch the sound server's directory");
        let ended = crate::wait::Process::of_child(&self.child).expect("watch the sound server");
        let mut announced = false;
        loop {
            let mut message = [0_u8; 4096];
            match notifications.recv(&mut message) {
                Ok(count) => announced |= readiness_announced(&message[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("read the private sound server's readiness: {error}"),
            }
            if announced && UnixStream::connect(&self.socket).is_ok() {
                return;
            }
            assert!(
                self.child
                    .try_wait()
                    .expect("inspect the sound server")
                    .is_none(),
                "the installed private sound server exited during startup:\n{}",
                self.diagnostic_tail(),
            );
            if announced && self.socket.exists() {
                // Bound and about to listen: nothing announces the listen.
                std::thread::yield_now();
            } else {
                crate::wait::first_ready(
                    &[
                        (notifications.as_fd(), crate::wait::Interest::Readable),
                        (created.as_fd(), crate::wait::Interest::Readable),
                        (ended.as_fd(), crate::wait::Interest::Readable),
                    ],
                    &|| deadline.checked_duration_since(real_now()),
                )
                .expect("wait for the sound server");
                created.forget().expect("read the directory's changes");
            }
            assert!(
                real_now() < deadline,
                "the installed private sound server never announced readiness and listened:\n{}",
                self.diagnostic_tail(),
            );
        }
    }
}

fn readiness_announced(message: &[u8]) -> bool {
    message
        .split(|byte| *byte == b'\n')
        .any(|line| line == b"READY=1")
}

impl Drop for PrivateServer {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ignored = rustix::process::kill_process(
                rustix::process::Pid::from_raw(self.child.id() as i32).expect("a child PID"),
                rustix::process::Signal::TERM,
            );
        }
        let deadline = real_now() + Duration::from_secs(30);
        if !matches!(
            crate::wait::child_exit(&mut self.child, &|| deadline
                .checked_duration_since(real_now())),
            Ok(Some(_))
        ) {
            let _ignored = self.child.kill();
            let _ignored = self.child.wait();
        }
        if std::thread::panicking() {
            eprintln!(
                "the owned sound-server diagnostic:\n{}",
                self.diagnostic_tail()
            );
        }
        let _ignored = std::fs::remove_dir_all(&self.directory);
    }
}

pub(crate) fn private_directory() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    loop {
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("sd-pulse-{}-{sequence}", std::process::id()));
        match std::fs::create_dir(&path) {
            Ok(()) => return path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("create a private sound server directory: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::readiness_announced;

    #[test]
    fn only_an_exact_readiness_line_confirms_the_private_server() {
        for message in [b"READY=1".as_slice(), b"STATUS=starting\nREADY=1\n"] {
            assert!(readiness_announced(message));
        }
        for message in [
            b"".as_slice(),
            b"STATUS=listening",
            b"READY=0",
            b"READY=10",
            b"NOT_READY=1",
            b" READY=1",
            b"READY=1\0",
        ] {
            assert!(!readiness_announced(message));
        }
    }
}
