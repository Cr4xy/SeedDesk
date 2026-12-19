//! Bounded, read-only evidence. No observation calls an application or activates a service.
use crate::dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
use crate::program::autostart::{read_bounded, StartupEntry};
#[path = "autostart_text.rs"]
pub mod text;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use text::Text;

const OBSERVATION: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.autostart_observation");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    Absent,
    Running,
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub presence: Presence,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_text: Option<Text>,
}
impl Evidence {
    pub fn new(presence: Presence, detail: Text) -> Self {
        Self {
            presence,
            detail: detail.english(),
            detail_text: Some(detail),
        }
    }
}
#[derive(Debug)]
struct Process {
    file: (u64, u64),
    executable: PathBuf,
    args: Option<Vec<String>>,
    graphical: Option<bool>,
}
#[derive(Default)]
pub struct Observations {
    processes: Vec<Process>,
    processes_complete: bool,
    names: BTreeSet<String>,
    buses_complete: bool,
}

fn vanished(path: &Path) -> bool {
    matches!(fs::metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

pub fn observe(proc_root: &Path, runtime: &Path, uid: u32) -> Observations {
    let mut result = Observations {
        processes_complete: true,
        buses_complete: true,
        ..Observations::default()
    };
    let mut sockets = BTreeSet::new();
    let standard = runtime.join("bus");
    match fs::symlink_metadata(&standard) {
        Ok(m) if m.file_type().is_socket() => {
            sockets.insert(standard);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => result.buses_complete = false,
    }
    let private = runtime.join("seeddesk/bus");
    match fs::read_dir(&private) {
        Ok(entries) => {
            for (i, entry) in entries.enumerate() {
                if i >= 256 {
                    result.buses_complete = false;
                    break;
                }
                match entry {
                    Ok(e) if e.file_type().is_ok_and(|t| t.is_socket()) => {
                        sockets.insert(e.path());
                    }
                    Ok(_) => {}
                    Err(_) => result.buses_complete = false,
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => result.buses_complete = false,
    }
    let Ok(entries) = fs::read_dir(proc_root) else {
        result.processes_complete = false;
        result.buses_complete = false;
        return result;
    };
    let deadline = OBSERVATION.deadline(Duration::from_secs(8));
    let mut observed = Vec::new();
    let mut bytes = 0;
    let mut protected = Vec::new();
    use seeddesk_core::process_facts::{self, ProcessObservation};
    for (index, entry) in entries.enumerate() {
        if index >= 32768 || OBSERVATION.expired(deadline) {
            result.processes_complete = false;
            result.buses_complete = false;
            break;
        }
        let Ok(entry) = entry else {
            result.processes_complete = false;
            continue;
        };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        match process_facts::belongs_to_user(&path, uid) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(_) => {
                if !vanished(&path) {
                    result.processes_complete = false;
                    result.buses_complete = false;
                }
                continue;
            }
        }
        let reference = match process_facts::reference(&path, pid) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(_) => {
                if !vanished(&path) {
                    result.processes_complete = false;
                    result.buses_complete = false;
                }
                continue;
            }
        };
        let observation = process_facts::inspect(proc_root, uid, reference);
        bytes += serde_json::to_vec(&observation).map_or(65536, |b| b.len());
        if bytes > 8 * 1024 * 1024 {
            result.processes_complete = false;
            result.buses_complete = false;
            break;
        }
        if !matches!(
            &observation,
            ProcessObservation::Gone
                | ProcessObservation::Present {
                    executable: Some(_),
                    arguments: Some(_),
                    session: Some(_)
                }
        ) && protected.len() < process_facts::MAX_REFERENCES
        {
            protected.push(reference);
        }
        observed.push((reference, observation));
    }
    // The broker reads only the selected same-user records whose permissions
    // prevented this worker from reading them. This is evidence, not admission.
    let recovered = if !cfg!(test) && !protected.is_empty() {
        std::env::var_os("SEEDDESK_GENERATION_CONTROL")
            .filter(|p| Path::new(p).is_absolute())
            .and_then(|p| process_facts::request(Path::new(&p), &protected).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    for (reference, local) in observed {
        let observation = recovered
            .iter()
            .find(|f| f.reference == reference)
            .map(|f| &f.observation)
            .unwrap_or(&local);
        match observation {
            ProcessObservation::Gone => {}
            ProcessObservation::Unavailable => {
                result.processes_complete = false;
                result.buses_complete = false;
            }
            ProcessObservation::Present {
                executable,
                arguments,
                session,
            } => {
                let graphical = session.as_ref().map(|s| {
                    if let Some(address) = &s.bus_address {
                        match socket_address(address.as_bytes()) {
                            Some(path) => {
                                sockets.insert(path);
                            }
                            None => result.buses_complete = false,
                        }
                    }
                    s.display.as_ref().is_some_and(|s| !s.is_empty())
                        || s.wayland_display.as_ref().is_some_and(|s| !s.is_empty())
                });
                if session.is_none() {
                    result.buses_complete = false;
                }
                match executable {
                    Some(file) => result.processes.push(Process {
                        file: (file.device, file.inode),
                        executable: PathBuf::from(
                            file.path.strip_suffix(" (deleted)").unwrap_or(&file.path),
                        ),
                        args: arguments.clone(),
                        graphical,
                    }),
                    None => result.processes_complete = false,
                }
            }
        }
    }
    for (index, socket) in sockets.into_iter().enumerate() {
        if index >= 64 || OBSERVATION.expired(deadline) {
            result.buses_complete = false;
            break;
        }
        match bus_names(&socket, uid, deadline) {
            Ok(names) => result.names.extend(names),
            // An observed address which cannot be contacted is unknown, including a stale socket.
            Err(_) => result.buses_complete = false,
        }
    }
    eprintln!(
        "autostart_observed processes={} processes_complete={} buses_complete={} services={}",
        result.processes.len(),
        result.processes_complete,
        result.buses_complete,
        result.names.len()
    );
    result
}

fn socket_address(address: &[u8]) -> Option<PathBuf> {
    let address = std::str::from_utf8(address).ok()?;
    let path = address.strip_prefix("unix:path=")?.split(',').next()?;
    if path.contains(';') {
        return None;
    }
    let mut bytes = Vec::new();
    let mut iter = path.bytes();
    while let Some(b) = iter.next() {
        bytes.push(if b == b'%' {
            let a = (iter.next()? as char).to_digit(16)?;
            let b = (iter.next()? as char).to_digit(16)?;
            (a * 16 + b) as u8
        } else {
            b
        });
    }
    use std::os::unix::ffi::OsStringExt;
    let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
    path.is_absolute().then_some(path)
}

fn bus_names(socket: &Path, uid: u32, deadline: Instant) -> anyhow::Result<BTreeSet<String>> {
    let mut connection = Connection::open(socket, uid)?;
    let serial = connection.send(Message::call(
        BUS_SERVICE,
        BUS_PATH,
        BUS_INTERFACE,
        "ListNames",
    ))?;
    let reply = connection.await_reply(serial)?;
    let [Value::Array { items, .. }] = reply.body.as_slice() else {
        anyhow::bail!("invalid bus inventory");
    };
    anyhow::ensure!(items.len() <= 4096, "bus inventory exceeds its bound");
    let mut names = BTreeSet::new();
    let mut checked = 0;
    for item in items {
        let Value::Str(name) = item else {
            anyhow::bail!("invalid bus name");
        };
        if name.starts_with(':') || name == BUS_SERVICE {
            continue;
        }
        anyhow::ensure!(
            checked < 256 && !OBSERVATION.expired(deadline),
            "bus owner inspection reached its bound"
        );
        checked += 1;
        // A process can point at a bus shared with other users. Its address
        // alone does not associate every service there with this session user.
        let serial = connection.send(
            Message::call(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "GetConnectionUnixUser",
            )
            .with_body(vec![Value::Str(name.clone())]),
        )?;
        let owner = connection.await_reply(serial)?;
        match owner.body.as_slice() {
            [Value::Uint32(owner)] if *owner == uid => {
                names.insert(name.clone());
            }
            [Value::Uint32(_)] => {}
            _ => anyhow::bail!("invalid service owner credentials"),
        }
    }
    Ok(names)
}

fn interpreter(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    matches!(
        name,
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "env"
            | "flatpak"
            | "snap"
            | "gtk-launch"
            | "gio"
            | "gapplication"
            | "java"
            | "node"
            | "ruby"
            | "perl"
            | "wine"
            | "systemctl"
            | "systemd-run"
            | "busybox"
            | "nohup"
            | "setsid"
            | "nice"
            | "ionice"
            | "taskset"
            | "dbus-run-session"
            | "dbus-launch"
            | "x-terminal-emulator"
    ) || ["python", "perl", "ruby", "lua", "tclsh"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}
fn profile(args: &[String]) -> Option<(&str, &str)> {
    let mut found = None;
    for (i, arg) in args.iter().enumerate() {
        for key in ["--profile", "--user-data-dir", "-P"] {
            let value = if arg == key {
                Some(args.get(i + 1)?.as_str())
            } else {
                arg.strip_prefix(key).and_then(|s| s.strip_prefix('='))
            };
            if let Some(value) = value {
                if value.is_empty() || found.is_some() {
                    return None;
                }
                found = Some((key, value));
            }
        }
    }
    found
}
impl Observations {
    /// Whether every target process and bus was read. Incomplete readings make `classify` return
    /// `Unknown` instead of proving absence, so one-shot session-start autostart retries rather
    /// than settling.
    pub fn complete(&self) -> bool {
        self.processes_complete && self.buses_complete
    }

    pub fn classify(&self, entry: &StartupEntry) -> Evidence {
        if let Some(name) = &entry.dbus_name {
            if self.names.contains(name) {
                return Evidence::new(Presence::Running, Text::BusRunning);
            }
            if self.buses_complete && self.processes_complete {
                return Evidence::new(Presence::Absent, Text::BusAbsent);
            }
            return Evidence::new(Presence::Unknown, Text::BusUnknown);
        }
        let Some(command) = entry.command.first() else {
            return Evidence::new(Presence::Unknown, Text::NoIdentity);
        };
        let Ok(meta) = fs::metadata(command) else {
            return Evidence::new(Presence::Unknown, Text::ExecutableUnreadable);
        };
        let file = (meta.dev(), meta.ino());
        let executable = fs::canonicalize(command).ok();
        // A script is identified by its exact path and arguments on the
        // interpreter the kernel's shebang names, never by that interpreter alone.
        if let Ok(script) = read_bounded(Path::new(command), 65536) {
            if let Some(line) = script
                .strip_prefix(b"#!")
                .and_then(|s| s.split(|b| *b == b'\n').next())
            {
                if let Ok(line) = std::str::from_utf8(line) {
                    let mut words = line.trim().splitn(2, char::is_whitespace);
                    if let Some(interpreter) = words.next().and_then(|p| fs::metadata(p).ok()) {
                        let mut args = Vec::new();
                        if let Some(option) = words.next().map(str::trim).filter(|s| !s.is_empty())
                        {
                            args.push(option.to_owned());
                        }
                        args.extend(entry.command.clone());
                        if self.processes.iter().any(|p| {
                            p.file == (interpreter.dev(), interpreter.ino())
                                && p.args.as_deref().and_then(|a| a.get(1..))
                                    == Some(args.as_slice())
                        }) {
                            return Evidence::new(Presence::Running, Text::ScriptRunning);
                        }
                    }
                }
            }
        }
        let mut ambiguous = false;
        for process in &self.processes {
            if process.file != file {
                // Package replacement can unlink an old inode while the running process still
                // points to the same path.
                if executable.as_ref() == Some(&process.executable) {
                    ambiguous = true;
                }
                continue;
            }
            // Missing arguments affect entries for this executable, while its
            // known identity still excludes unrelated executables.
            let Some(args) = process.args.as_deref() else {
                ambiguous = true;
                continue;
            };
            if args.get(1..) == entry.command.get(1..)
                && args
                    .first()
                    .is_some_and(|a| Path::new(a).file_name() == Path::new(command).file_name())
                && (!interpreter(Path::new(command))
                    || entry.command.get(1).is_some_and(|script| {
                        Path::new(script).is_absolute()
                            && fs::metadata(script).is_ok_and(|m| m.is_file())
                    }))
            {
                return Evidence::new(
                    Presence::Running,
                    match process.graphical {
                        Some(true) => Text::GraphicalRunning,
                        Some(false) => Text::BackgroundRunning,
                        None => Text::AttachmentUnknown,
                    },
                );
            }
            if !matches!((profile(args), profile(&entry.command)), (Some((a, x)), Some((b, y))) if a == b && x != y)
            {
                ambiguous = true;
            }
        }
        let mut header = [0; 4];
        use std::io::Read;
        let native = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(command)
            .and_then(|mut f| {
                if !f.metadata()?.is_file() {
                    return Err(std::io::Error::other("not an executable file"));
                }
                f.read_exact(&mut header)
            })
            .is_ok()
            && header == *b"\x7fELF";
        if !self.processes_complete || ambiguous || !native || interpreter(Path::new(command)) {
            Evidence::new(Presence::Unknown, Text::ProcessUnknown)
        } else {
            Evidence::new(Presence::Absent, Text::ProcessAbsent)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn entry(command: Vec<String>) -> StartupEntry {
        StartupEntry {
            id: "fixture.desktop".into(),
            name: "Fixture".into(),
            path: "/config/fixture.desktop".into(),
            command,
            dbus_name: None,
            terminal: false,
            directory: None,
            reason: None,
            reason_text: None,
        }
    }
    fn process(command: &[String], graphical: Option<bool>) -> Process {
        let m = fs::metadata(&command[0]).unwrap();
        Process {
            file: (m.dev(), m.ino()),
            executable: fs::canonicalize(&command[0]).unwrap(),
            args: Some(command.into()),
            graphical,
        }
    }
    #[test]
    fn empty_process_arguments_remain_part_of_identity() {
        let proc = tempfile::tempdir().unwrap();
        let process = proc.path().join("123");
        fs::create_dir(&process).unwrap();
        let uid = unsafe { libc::getuid() };
        seeddesk_atomic_file::write(
            process.join("status"),
            format!("Uid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
        )
        .unwrap();
        seeddesk_atomic_file::write(process.join("stat"), fs::read("/proc/self/stat").unwrap())
            .unwrap();
        std::os::unix::fs::symlink("/bin/sleep", process.join("exe")).unwrap();
        seeddesk_atomic_file::write(process.join("cmdline"), b"/bin/sleep\x00infinity\x00\x00")
            .unwrap();
        seeddesk_atomic_file::write(process.join("environ"), b"").unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let obs = observe(proc.path(), runtime.path(), unsafe { libc::getuid() });
        assert_eq!(
            obs.classify(&entry(vec!["/bin/sleep".into(), "infinity".into()]))
                .presence,
            Presence::Unknown
        );
        assert_eq!(
            obs.classify(&entry(vec![
                "/bin/sleep".into(),
                "infinity".into(),
                "".into()
            ]))
            .presence,
            Presence::Running
        );
    }
    #[test]
    fn exact_executable_and_arguments_identify_a_real_same_user_child() {
        let exe = fs::canonicalize("/bin/sleep").unwrap();
        let command = vec![exe.to_string_lossy().into_owned(), "infinity".into()];
        let _child = ChildGuard(
            Command::new(&exe)
                .arg("infinity")
                .env_clear()
                .spawn()
                .unwrap(),
        );
        let runtime = tempfile::tempdir().unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        loop {
            let evidence = observe(Path::new("/proc"), runtime.path(), unsafe {
                libc::getuid()
            })
            .classify(&entry(command.clone()));
            if evidence.presence == Presence::Running {
                assert!(evidence.detail.contains("background"));
                break;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "{evidence:?}"
            );
            // A process finishing its exec announces it to no other; look again.
            std::thread::yield_now();
        }
    }
    /// spawn returns before exec completes, so /proc/{pid}/exe briefly still points to the parent.
    fn await_exec(child: &Child, executable: &Path) {
        let expected = fs::canonicalize(executable).unwrap();
        let record = PathBuf::from(format!("/proc/{}/exe", child.id()));
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        while fs::read_link(&record).ok().as_deref() != Some(expected.as_path()) {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the child never finished executing {}",
                expected.display()
            );
            std::thread::yield_now();
        }
    }
    #[test]
    fn oversized_arguments_only_make_the_matching_native_executable_uncertain() {
        use std::os::unix::process::CommandExt;
        // The real process remains alive, but its argv exceeds the inspector's
        // bound. Isolate its proc entry so other test or host processes cannot
        // influence whether negative evidence is complete.
        let child = ChildGuard(
            Command::new("/bin/sleep")
                .arg0("x".repeat(10000))
                .arg("60")
                .env_clear()
                .spawn()
                .unwrap(),
        );
        await_exec(&child.0, Path::new("/bin/sleep"));
        let proc = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            format!("/proc/{}", child.0.id()),
            proc.path().join(child.0.id().to_string()),
        )
        .unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let observations = observe(proc.path(), runtime.path(), unsafe { libc::getuid() });
        assert!(observations.processes_complete);
        assert_eq!(observations.processes.len(), 1);
        assert!(observations.processes[0].args.is_none());
        assert_eq!(
            observations
                .classify(&entry(vec!["/bin/true".into()]))
                .presence,
            Presence::Absent
        );
        assert_eq!(
            observations
                .classify(&entry(vec!["/bin/sleep".into(), "infinity".into()]))
                .presence,
            Presence::Unknown
        );
    }
    #[test]
    fn a_real_shebang_process_is_identified_by_its_script_and_arguments() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("fixture");
        // Written in a child so no concurrent fork holds the write FD open (ETXTBSY).
        seeddesk_test_seal::descriptors::write_executable(&script, b"#!/bin/sh\nread line\n")
            .unwrap();
        let _child = ChildGuard(
            Command::new(&script)
                .arg("profile-one")
                .env_clear()
                .stdin(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let command = vec![script.to_string_lossy().into_owned(), "profile-one".into()];
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        loop {
            let observations = observe(Path::new("/proc"), directory.path(), unsafe {
                libc::getuid()
            });
            if observations.classify(&entry(command.clone())).presence == Presence::Running {
                assert_eq!(
                    observations
                        .classify(&entry(vec![command[0].clone(), "profile-two".into()]))
                        .presence,
                    Presence::Unknown
                );
                break;
            }
            assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
            std::thread::yield_now();
        }
    }
    #[test]
    fn same_name_interpreters_profiles_and_incomplete_evidence_are_not_absence() {
        let command = vec!["/bin/sleep".into(), "--profile=one".into()];
        let other = vec!["/bin/sleep".into(), "--profile=two".into()];
        let mut obs = Observations {
            processes: vec![process(&other, Some(true))],
            processes_complete: true,
            buses_complete: true,
            ..Default::default()
        };
        assert_eq!(
            obs.classify(&entry(command.clone())).presence,
            Presence::Absent
        );
        obs.processes = vec![process(&command, Some(true))];
        let evidence = obs.classify(&entry(command.clone()));
        assert_eq!(evidence.presence, Presence::Running);
        assert!(evidence.detail.contains("separate"));
        obs.processes = vec![process(&["/bin/sleep".into(), "other".into()], Some(false))];
        assert_eq!(obs.classify(&entry(command)).presence, Presence::Unknown);
        obs.processes = vec![process(
            &["/bin/sh".into(), "/unrelated/script".into()],
            Some(false),
        )];
        assert_eq!(
            obs.classify(&entry(vec!["/bin/sh".into(), "/wanted/script".into()]))
                .presence,
            Presence::Unknown
        );
        // Same basename, different executable inode.
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("sleep");
        fs::copy("/bin/sleep", &copy).unwrap();
        obs.processes = vec![process(
            &[copy.to_string_lossy().into_owned(), "infinity".into()],
            None,
        )];
        assert_eq!(
            obs.classify(&entry(vec!["/bin/sleep".into(), "infinity".into()]))
                .presence,
            Presence::Absent
        );
        obs.processes_complete = false;
        assert_eq!(
            obs.classify(&entry(vec!["/bin/true".into()])).presence,
            Presence::Unknown
        );
    }
    #[test]
    fn replacing_a_running_executable_is_unknown_instead_of_absent() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("fixture");
        // Copied in a child so no concurrent fork holds the write FD open (ETXTBSY).
        seeddesk_test_seal::descriptors::write_executable(
            &executable,
            &fs::read("/bin/sleep").unwrap(),
        )
        .unwrap();
        let child = ChildGuard(
            Command::new(&executable)
                .arg("infinity")
                .env_clear()
                .spawn()
                .unwrap(),
        );
        // Before the rename: the child must be running the file it replaces.
        await_exec(&child.0, &executable);
        let replacement = directory.path().join("replacement");
        fs::copy("/bin/sleep", &replacement).unwrap();
        fs::rename(replacement, &executable).unwrap();
        let proc = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            format!("/proc/{}", child.0.id()),
            proc.path().join(child.0.id().to_string()),
        )
        .unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let observations = observe(proc.path(), runtime.path(), unsafe { libc::getuid() });
        assert!(observations.processes_complete);
        assert_eq!(
            observations
                .classify(&entry(vec![
                    executable.to_string_lossy().into_owned(),
                    "infinity".into()
                ]))
                .presence,
            Presence::Unknown
        );
    }

    #[test]
    fn relative_interpreter_arguments_do_not_identify_a_script_in_another_directory() {
        let directory = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(directory.path().join("worker.sh"), "read value\n").unwrap();
        let command = vec!["/bin/sh".to_owned(), "worker.sh".to_owned()];
        let _child = ChildGuard(
            Command::new(&command[0])
                .arg(&command[1])
                .current_dir(directory.path())
                .stdin(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let runtime = tempfile::tempdir().unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        loop {
            let observations = observe(Path::new("/proc"), runtime.path(), unsafe {
                libc::getuid()
            });
            if observations
                .processes
                .iter()
                .any(|p| p.args.as_ref() == Some(&command))
            {
                let mut startup = entry(command.clone());
                startup.directory = Some(runtime.path().into());
                assert_eq!(observations.classify(&startup).presence, Presence::Unknown);
                break;
            }
            assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
            std::thread::yield_now();
        }
    }

    #[test]
    fn no_companion_is_valid_but_an_unreachable_observed_bus_is_unknown() {
        let proc = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let mut service = entry(vec![]);
        service.dbus_name = Some("org.example.Startup".into());
        let obs = observe(proc.path(), runtime.path(), unsafe { libc::getuid() });
        assert_eq!(obs.classify(&service).presence, Presence::Absent);
        let socket = std::os::unix::net::UnixListener::bind(runtime.path().join("bus")).unwrap();
        drop(socket);
        let obs = observe(proc.path(), runtime.path(), unsafe { libc::getuid() });
        assert_eq!(obs.classify(&service).presence, Presence::Unknown);
        let missing = observe(&proc.path().join("missing"), runtime.path(), unsafe {
            libc::getuid()
        });
        assert_eq!(
            missing.classify(&entry(vec!["/bin/true".into()])).presence,
            Presence::Unknown
        );
    }
    #[test]
    fn isolated_companion_bus_is_observed_without_activation() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus");
        let mut daemon = ChildGuard(
            Command::new("/usr/bin/dbus-daemon")
                .args(["--session", "--nofork", "--nopidfile"])
                .arg(format!("--address=unix:path={}", socket.display()))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        // The daemon binds the path before it listens on it, so a path that
        // exists can still refuse the connection made next.
        assert!(
            Connection::wait_until_listening(&socket),
            "the session bus never answered on its socket"
        );
        assert!(daemon.0.try_wait().unwrap().is_none());
        let uid = unsafe { libc::getuid() };
        let mut companion = Connection::open(&socket, uid).unwrap();
        let serial = companion
            .send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName").with_body(vec![
                    Value::Str("org.example.Startup".into()),
                    Value::Uint32(0),
                ]),
            )
            .unwrap();
        companion.await_reply(serial).unwrap();
        let proc = tempfile::tempdir().unwrap();
        let mut app = entry(vec![]);
        app.dbus_name = Some("org.example.Startup".into());
        assert_eq!(
            observe(proc.path(), dir.path(), uid)
                .classify(&app)
                .presence,
            Presence::Running
        );
        let serial = companion
            .send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "ReleaseName")
                    .with_body(vec![Value::Str("org.example.Startup".into())]),
            )
            .unwrap();
        companion.await_reply(serial).unwrap();
        assert_eq!(
            observe(proc.path(), dir.path(), uid)
                .classify(&app)
                .presence,
            Presence::Absent
        );
        assert!(companion
            .receive()
            .unwrap()
            .iter()
            .all(|m| m.kind != crate::dbus::MessageKind::MethodCall));
    }
}
