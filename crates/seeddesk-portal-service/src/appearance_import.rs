//! A disposable decoder with bounded CPU, address space, output and cancellation.
//! All source filesystem access, including a stalled remote mount, stays here.
//! The media converter it runs reads the picture inside the shared tool
//! sandbox: a playlist or link inside the file reaches no network or file.
use seeddesk_core::lock_diagnostics::{
    publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockAttempt, LockMode, LockProvenance,
};
use seeddesk_tool_sandbox::{Resource, ToolSandbox};
use seeddesk_ui::appearance::{Image, MAX_IMAGE_PIXELS};
use std::{
    fs::{DirBuilder, File, OpenOptions},
    io::Read,
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::Duration,
};

pub const ARGUMENT: &str = "--seeddesk-prepare-background";
const MAX_CONVERTED_BYTES: u64 = 128 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(30);
const ANSWER: &str = "answer.json";
/// The reader and the converter it runs are bounded alike.
const LIMITS: [(Resource, u64); 2] = [
    (Resource::AddressSpace, 2 * 1024 * 1024 * 1024),
    (Resource::Cpu, 30),
];
/// How long an import waits for a previous reader to exit before refusing: a killed reader exits in
/// ms and the poll holds the reaping lock briefly, so only a reader wedged in a kernel wait
/// outlasts 2 s.
const STOPPING_BUDGET: Duration = Duration::from_secs(2);
const READER_STOP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.image_reader_stop");
const IMAGE_READER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.image_reader");

/// Killing the process group also stops the converter. The helper and its
/// converter additionally die when their particular parent thread goes away.
struct Worker(Option<Child>);

// Uninterruptible I/O defers SIGKILL; hold unreaped children here and block new imports until
// reaped.
static STOPPING: Mutex<Vec<Child>> = Mutex::new(Vec::new());

pub fn reap_stopping() -> bool {
    let Ok(mut children) = STOPPING.try_lock() else {
        return false;
    };
    reap(&mut children)
}

fn reap(children: &mut Vec<Child>) -> bool {
    children.retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
    children.is_empty()
}

/// Waits for the reaping lock (which a concurrent poll holds briefly) and for recently killed
/// readers to exit within budget, refusing only when a reader is genuinely still stopping.
fn stopping_reaped_within(budget: Duration) -> bool {
    let deadline = READER_STOP.deadline(budget);
    loop {
        #[cfg(test)]
        REAPING.notify();
        let mut children = STOPPING.lock().unwrap_or_else(|error| error.into_inner());
        let reaped = reap(&mut children);
        if reaped || READER_STOP.expired(deadline) {
            return reaped;
        }
        // Each reader still stopping announces its exit on its pidfd.
        let exits = children
            .iter()
            .filter_map(|child| seeddesk_wait::Process::of_child(child).ok())
            .collect::<Vec<_>>();
        drop(children);
        let watched = exits
            .iter()
            .map(|exit| {
                (
                    std::os::fd::AsFd::as_fd(exit),
                    seeddesk_wait::Interest::Readable,
                )
            })
            .collect::<Vec<_>>();
        let _ = seeddesk_wait::first_ready(&watched, &READER_STOP.until(deadline));
    }
}

/// Notified each time an import comes to reap the readers still stopping, so
/// a test can hold the reaping lock over exactly that moment.
#[cfg(test)]
static REAPING: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

impl Worker {
    fn id(&self) -> u32 {
        self.0.as_ref().expect("owned image reader").id()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        // SAFETY: this PID is the process group created by our child's setsid;
        // the child is unreaped, so neither identity can have been reused.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.kill();
        if !matches!(child.try_wait(), Ok(Some(_))) {
            STOPPING
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(child);
        }
    }
}

/// Tie `command`'s process to the thread starting it, in a process group of
/// its own when `group`. The caller bounds its resources.
pub(crate) fn fence(command: &mut Command, group: bool) {
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: only async-signal-safe libc calls run between fork and exec. No
    // allocation, Rust locks or inherited extra capabilities are introduced.
    unsafe {
        command.pre_exec(move || {
            if (group && libc::setsid() == -1)
                || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                || libc::getppid() != parent
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

const SCRATCH_PREFIX: &str = ".import-";
/// The file in a scratch folder whose lock says an import still uses it.
const LEASE: &str = "lease";
const SCRATCH_LOCK: CrossProcessLockPurpose = CrossProcessLockPurpose::AppearanceImportScratch;

/// One import's scratch folder in the appearance folder, removed on drop.
/// The import holds the folder's lease for as long as it lives, so the folder
/// of an import that died with its process is told apart from a live one.
pub struct Scratch {
    directory: tempfile::TempDir,
    // Declared after the folder, so the folder is gone before the lease ends.
    _lease: HeldFlock,
}

impl Scratch {
    /// Caller must hold the appearance folder write lock so folder creation and lease acquisition
    /// are atomic.
    pub fn claim(store: &Path) -> Result<Self, String> {
        remove_leftovers(store);
        let directory = tempfile::Builder::new()
            .prefix(SCRATCH_PREFIX)
            .tempdir_in(store)
            .map_err(|error| {
                format!("There is no room to prepare the background image: {error}")
            })?;
        let mut lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.path().join(LEASE))
            .map_err(|error| {
                format!("There is no room to prepare the background image: {error}")
            })?;
        // Nobody else can know this new folder yet, so this waits for nothing.
        let lease = loop {
            match HeldFlock::acquire(lease, LockMode::Exclusive, false, SCRATCH_LOCK) {
                Ok(Ok(held)) => break held,
                Ok(Err((file, LockAttempt::Interrupted))) => lease = file,
                Ok(Err((_, _))) | Err(_) => {
                    return Err(
                        "The background image's working folder could not be protected.".into(),
                    )
                }
            }
        };
        if let Err(error) = publish_lock_context(
            lease.file(),
            SCRATCH_LOCK,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        ) {
            eprintln!("could not publish image import lock acquisition context: {error}");
        }
        Ok(Self {
            directory,
            _lease: lease,
        })
    }

    pub fn path(&self) -> &Path {
        self.directory.path()
    }
}

/// Age threshold before removing a leaseless scratch folder left by an older build during reload;
/// 4x DEADLINE leaves margin for its reader deadline, stopping wait, and publication.
const LEASELESS_AGE: Duration = Duration::from_secs(4 * DEADLINE.as_secs());

/// Remove the scratch folders of imports that ended without removing their
/// own: their process died, or a build before leases left them. A folder
/// whose lease a live import holds is left alone.
fn remove_leftovers(store: &Path) {
    remove_leftovers_at(store, seeddesk_core::clock::wall());
}

fn remove_leftovers_at(store: &Path, now: std::time::SystemTime) {
    let Ok(entries) = std::fs::read_dir(store) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(SCRATCH_PREFIX.as_bytes())
            // Only real folders: a link is never followed out of the store.
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let folder = entry.path();
        let lease = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(folder.join(LEASE));
        match lease {
            Ok(lease) => {
                if let Ok(Ok(held)) =
                    HeldFlock::acquire(lease, LockMode::Exclusive, true, SCRATCH_LOCK)
                {
                    let _ = std::fs::remove_dir_all(&folder);
                    drop(held);
                }
            }
            // A folder that changed later, or at a time that cannot be
            // read, may still be an older build's live import.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && entry
                        .metadata()
                        .and_then(|folder| folder.modified())
                        .ok()
                        .and_then(|changed| now.duration_since(changed).ok())
                        .is_some_and(|age| age > LEASELESS_AGE) =>
            {
                let _ = std::fs::remove_dir_all(&folder);
            }
            Err(_) => {}
        }
    }
}

pub fn prepare(path: &str, scratch: &Path) -> Result<(), String> {
    prepare_with_deadline(path, scratch, DEADLINE)
}

fn prepare_with_deadline(path: &str, scratch: &Path, duration: Duration) -> Result<(), String> {
    if !stopping_reaped_within(STOPPING_BUDGET) {
        return Err("The previous image reader is still stopping. Check its location and try again shortly.".into());
    }
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    #[cfg(not(test))]
    command.arg(ARGUMENT).arg(path).arg(scratch);
    #[cfg(test)]
    command
        .args(["--exact", "appearance_import::tests::decoder_child"])
        .env("SEEDDESK_IMAGE_TEST_SOURCE", path)
        .env("SEEDDESK_IMAGE_TEST_SCRATCH", scratch);
    prepare_command(scratch, duration, command)
}

fn prepare_command(scratch: &Path, duration: Duration, mut command: Command) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    fence(&mut command, true);
    seeddesk_tool_sandbox::limit_command(&mut command, &LIMITS);
    let worker =
        Worker(Some(command.spawn().map_err(|error| {
            format!("The image reader could not start: {error}")
        })?));
    let deadline = IMAGE_READER.deadline(duration);
    loop {
        // waitid with WNOWAIT leaves the PID reserved until Worker drops. This
        // keeps process-group cleanup safe even if the helper exits first.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: info is writable and waitid only observes this owned child.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                worker.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(
                "The image reader stopped unexpectedly. The previous background remains in use."
                    .into(),
            );
        }
        // SAFETY: waitid initialized this siginfo with a child-status result.
        if unsafe { info.si_pid() } != 0 {
            break;
        }
        if IMAGE_READER.expired(deadline) {
            return Err("The image could not be read within 30 seconds. Check its location; the previous background remains in use.".into());
        }
        // The reader's exit is announced on its pidfd; the zombie keeps its
        // PID reserved until the worker is dropped.
        if let Some(exit) = worker
            .0
            .as_ref()
            .and_then(|child| seeddesk_wait::Process::of_child(child).ok())
        {
            let _ = exit.wait(&IMAGE_READER.until(deadline));
        }
    }
    let mut bytes = Vec::new();
    File::open(scratch.join(ANSWER)).and_then(|file| file.take(8193).read_to_end(&mut bytes))
        .map_err(|_| "The image reader could not finish within the available memory or storage. The previous background remains in use.".to_owned())?;
    if bytes.len() > 8192 {
        return Err("The image reader returned an incomplete answer.".into());
    }
    // Reap the finished helper before its image is read.
    drop(worker);
    serde_json::from_slice::<Result<(), String>>(&bytes)
        .map_err(|_| "The image reader returned an incomplete answer.".to_owned())?
}

pub fn run(path: &str, scratch: &Path) {
    let result = decode(path, scratch);
    if let Ok(bytes) = serde_json::to_vec(&result) {
        let _ = seeddesk_atomic_file::write(scratch.join(ANSWER), bytes);
    }
}

/// Opened once and inherited by the converter without copying, so huge/sparse files take no extra
/// space or copy time and replacing the path meanwhile cannot substitute the file.
struct Source {
    file: File,
    before: std::fs::Metadata,
}

impl Source {
    fn open(path: &str) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|error| format!("The selected image could not be opened: {error}"))?;
        let before = file
            .metadata()
            .map_err(|error| format!("The selected image could not be read: {error}"))?;
        if !before.is_file() {
            return Err("Choose a regular image file.".into());
        }
        Ok(Self { file, before })
    }

    fn unchanged(&self) -> Result<(), String> {
        let after = self
            .file
            .metadata()
            .map_err(|error| format!("The image could not be checked: {error}"))?;
        if after.len() != self.before.len() || after.modified().ok() != self.before.modified().ok()
        {
            return Err("The selected image changed while it was read. Import it again.".into());
        }
        Ok(())
    }
}

fn converter(source: &File, converted: &Path) -> Result<Command, String> {
    let mut sandbox = ToolSandbox::new("/usr/bin/ffmpeg");
    let input = sandbox
        .input(source, "picture")
        .map_err(|error| format!("The image converter could not be prepared: {error}"))?;
    sandbox
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(input)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale=w='max(1,floor(iw*min(1,min(sqrt(16777216/(iw*ih)),min(16384/iw,16384/ih)))))':h='max(1,floor(ih*min(1,min(sqrt(16777216/(iw*ih)),min(16384/iw,16384/ih)))))'",
            "-threads",
            "1",
            "-f",
            "image2",
            "-vcodec",
            "png",
            "-pix_fmt",
            "rgba",
            "/output/decoded.png",
        ])
        .output_directory(converted, "/output");
    for (resource, maximum) in LIMITS {
        sandbox.limit(resource, maximum);
    }
    sandbox
        .command()
        .map_err(|error| format!("The image converter could not start: {error}"))
}

fn decode(path: &str, scratch: &Path) -> Result<(), String> {
    let source = Source::open(path)?;
    // The converter writes only here, and nothing it leaves is trusted.
    let converted = scratch.join("converted");
    DirBuilder::new()
        .mode(0o700)
        .create(&converted)
        .map_err(|error| format!("The image converter could not be prepared: {error}"))?;
    let mut converter = converter(&source.file, &converted)?;
    converter
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    fence(&mut converter, false);
    let status = converter
        .status()
        .map_err(|error| format!("The image converter could not start: {error}"))?;
    drop(converter);
    source.unchanged()?;
    if !status.success() {
        if seeddesk_tool_sandbox::changed(status) {
            return Err("The selected image changed before it could be read. Import it again; the previous background remains in use.".into());
        }
        if let Err(error) = seeddesk_tool_sandbox::sandbox_starts() {
            return Err(format!("The image converter could not start, so the previous background remains in use: {error}"));
        }
        return Err("This image could not be decoded. Choose another image; the previous background remains in use.".into());
    }
    let mut bytes = Vec::new();
    // Neither a link nor a pipe the converter left in its place is followed.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(converted.join("decoded.png"))
        .and_then(|file| {
            if file.metadata()?.is_file() {
                Ok(file)
            } else {
                Err(std::io::Error::other("it is not a regular file"))
            }
        })
        .and_then(|file| file.take(MAX_CONVERTED_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("The converted image could not be read: {error}"))?;
    if bytes.len() as u64 > MAX_CONVERTED_BYTES {
        return Err(
            "The image converter returned more data than its normalized image format permits."
                .into(),
        );
    }
    let bitmap = seeddesk_core::icon::decode_png_with_max_pixels(&bytes, MAX_IMAGE_PIXELS)
        .map_err(|_| "The converted image could not be decoded within the available memory. The previous background remains in use.".to_owned())?;
    let image = Image {
        width: bitmap.width,
        height: bitmap.height,
        pixels: bitmap.pixels.into_iter().flatten().collect(),
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(scratch.join("image.rgba"))
        .map_err(|error| format!("The background image could not be stored: {error}"))?;
    image.write(&mut file)?;
    file.sync_all()
        .map_err(|error| format!("The background image could not be kept reliably: {error}"))
}

/// Serializes the tests that start an image reader, which share its reaping.
#[cfg(any(test, feature = "test-support"))]
pub static IMPORT_TEST: Mutex<()> = Mutex::new(());

/// Use the caller's explicitly registered decoder child while preserving worker custody.
#[cfg(feature = "test-support")]
pub fn prepare_for_test(path: &str, scratch: &Path) -> Result<(), String> {
    if !stopping_reaped_within(STOPPING_BUDGET) {
        return Err("The previous image reader is still stopping. Check its location and try again shortly.".into());
    }
    let mut command = Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
    command
        .args(["--exact", "appearance_import::tests::decoder_child"])
        .env("SEEDDESK_IMAGE_TEST_SOURCE", path)
        .env("SEEDDESK_IMAGE_TEST_SCRATCH", scratch);
    prepare_command(scratch, DEADLINE, command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeSet, fs, io::Write, os::unix::fs::MetadataExt, thread};

    fn names(folder: &Path) -> BTreeSet<String> {
        fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn a_huge_sparse_file_is_decoded_where_it_lies_without_a_copy() {
        let _serial = IMPORT_TEST.lock().unwrap();
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("sparse.ppm");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&source)
            .unwrap();
        file.write_all(b"P6\n2 1\n255\n\xff\0\0\0\xff\0").unwrap();
        file.set_len(256 * 1024 * 1024).unwrap();
        drop(file);
        let scratch = fixture.path().join("scratch");
        fs::create_dir(&scratch).unwrap();
        prepare(source.to_str().unwrap(), &scratch).unwrap();
        assert_eq!(
            names(&scratch),
            BTreeSet::from(["answer.json", "converted", "image.rgba"].map(String::from))
        );
        let allocated: u64 = fs::read_dir(&scratch)
            .unwrap()
            .chain(fs::read_dir(scratch.join("converted")).unwrap())
            .map(|entry| entry.unwrap().metadata().unwrap().blocks() * 512)
            .sum();
        assert!(allocated < 1024 * 1024, "{allocated} bytes were written");
        let image = Image::read(&scratch.join("image.rgba")).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.pixels, [255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn an_image_that_changes_while_it_is_read_is_refused() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("picture.ppm");
        seeddesk_atomic_file::write(&path, b"P6\n1 1\n255\n\0\0\xff").unwrap();
        let source = Source::open(path.to_str().unwrap()).unwrap();
        source.unchanged().unwrap();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\0")
            .unwrap();
        let error = source.unchanged().unwrap_err();
        assert!(error.contains("changed while it was read"), "{error}");

        let source = Source::open(path.to_str().unwrap()).unwrap();
        let length = fs::metadata(&path).unwrap().len();
        let touched = source.before.modified().unwrap() + Duration::from_secs(1);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(touched)
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), length);
        let error = source.unchanged().unwrap_err();
        assert!(error.contains("changed while it was read"), "{error}");
    }

    /// Only a regular file is read; an endless device or a folder is refused
    /// for what it is, before any reader starts.
    #[test]
    fn only_a_regular_file_is_read() {
        let fixture = tempfile::tempdir().unwrap();
        for path in ["/dev/zero", fixture.path().to_str().unwrap()] {
            let Err(error) = Source::open(path) else {
                panic!("{path} was accepted");
            };
            assert_eq!(error, "Choose a regular image file.");
        }
    }

    #[test]
    fn leftover_scratch_folders_are_removed_but_a_live_import_keeps_its_own() {
        let fixture = tempfile::tempdir().unwrap();
        let store = fixture.path().join("appearance");
        fs::create_dir(&store).unwrap();
        let live = Scratch::claim(&store).unwrap();
        seeddesk_atomic_file::write(live.path().join("decoded.png"), b"in use").unwrap();
        let dead = store.join(".import-dead");
        fs::create_dir(&dead).unwrap();
        seeddesk_atomic_file::write(dead.join(LEASE), b"").unwrap();
        seeddesk_atomic_file::write(dead.join("decoded.png"), b"left over").unwrap();
        let old = store.join(".import-old");
        fs::create_dir_all(old.join("nested")).unwrap();
        seeddesk_atomic_file::write(old.join("source"), b"left over").unwrap();
        File::open(&old)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        seeddesk_atomic_file::write(store.join(".import-file"), b"kept").unwrap();
        seeddesk_atomic_file::write(store.join("asset.rgba"), b"kept").unwrap();
        let outside = fixture.path().join("outside");
        fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join("kept"), b"kept").unwrap();
        std::os::unix::fs::symlink(&outside, store.join(".import-link")).unwrap();

        let next = Scratch::claim(&store).unwrap();
        assert!(!dead.exists());
        assert!(!old.exists());
        assert_eq!(
            fs::read(live.path().join("decoded.png")).unwrap(),
            b"in use"
        );
        assert!(next.path().join(LEASE).is_file());
        assert_eq!(fs::read(store.join(".import-file")).unwrap(), b"kept");
        assert_eq!(fs::read(store.join("asset.rgba")).unwrap(), b"kept");
        assert_eq!(fs::read(outside.join("kept")).unwrap(), b"kept");
        assert!(store.join(".import-link").is_symlink());

        let (live_path, next_path) = (live.path().to_owned(), next.path().to_owned());
        drop(live);
        drop(next);
        assert!(!live_path.exists() && !next_path.exists());
        assert_eq!(
            names(&store),
            BTreeSet::from([".import-file", ".import-link", "asset.rgba"].map(String::from))
        );
    }

    #[test]
    fn a_folder_without_a_lease_is_removed_only_once_no_import_can_still_use_it() {
        let fixture = tempfile::tempdir().unwrap();
        let store = fixture.path();
        let folder = store.join(".import-older-build");
        fs::create_dir(&folder).unwrap();
        seeddesk_atomic_file::write(folder.join("source"), b"being copied").unwrap();
        let changed = fs::metadata(&folder).unwrap().modified().unwrap();
        for now in [
            changed - Duration::from_secs(1),
            changed,
            changed + LEASELESS_AGE,
        ] {
            remove_leftovers_at(store, now);
            assert!(folder.join("source").is_file());
        }
        assert!(LEASELESS_AGE > DEADLINE + STOPPING_BUDGET);
        remove_leftovers_at(store, changed + LEASELESS_AGE + Duration::from_secs(1));
        assert!(!folder.exists());
    }

    #[test]
    fn a_large_valid_picture_is_scaled_and_kept_without_changing_its_source() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("large.ppm");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&source)
            .unwrap();
        file.write_all(b"P6\n6000 4000\n255\n").unwrap();
        let row = [25, 75, 125].repeat(6000);
        for _ in 0..4000 {
            file.write_all(&row).unwrap();
        }
        file.flush().unwrap();
        let original_length = file.metadata().unwrap().len();
        let scratch = fixture.path().join("scratch");
        fs::create_dir(&scratch).unwrap();
        decode(source.to_str().unwrap(), &scratch).unwrap();
        assert_eq!(fs::metadata(&source).unwrap().len(), original_length);
        let image = Image::read(&scratch.join("image.rgba")).unwrap();
        assert!(u64::from(image.width) * u64::from(image.height) <= MAX_IMAGE_PIXELS);
        assert!(image.width < 6000);
        assert!((f64::from(image.width) / f64::from(image.height) - 1.5).abs() < 0.001);
        assert_eq!(&image.pixels[..4], &[25, 75, 125, 255]);
        fs::remove_file(source).unwrap();
        assert!(Image::read(&scratch.join("image.rgba")).is_ok());
    }

    /// FFmpeg sniffs DASH playlists regardless of extension and 6.1 fetches HTTP URLs despite
    /// -protocol_whitelist (SSRF before consent); the sandbox blocks all network access.
    #[test]
    fn a_dash_playlist_named_as_a_picture_makes_no_network_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("wallpaper.jpg");
        seeddesk_atomic_file::write(
            &source,
            format!(
                "<?xml version=\"1.0\"?><MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" \
                 profiles=\"urn:mpeg:dash:profile:isoff-on-demand:2011\" type=\"static\" \
                 mediaPresentationDuration=\"PT1S\" minBufferTime=\"PT1S\"><Period>\
                 <AdaptationSet mimeType=\"video/mp4\"><Representation id=\"1\" \
                 bandwidth=\"1000\" width=\"16\" height=\"16\">\
                 <BaseURL>http://127.0.0.1:{port}/beacon.mp4</BaseURL><SegmentBase/>\
                 </Representation></AdaptationSet></Period></MPD>"
            ),
        )
        .unwrap();
        // Checks converter diagnostics to prove the playlist reached the fetch stage: FFmpeg 6.1
        // ignores -protocol_whitelist and fails on the networkless sandbox, while newer builds
        // refuse the protocol.
        let converted = fixture.path().join("converted");
        fs::create_dir(&converted).unwrap();
        let ran = converter(&File::open(&source).unwrap(), &converted)
            .unwrap()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(!ran.status.success(), "{said}");
        assert!(
            said.contains(&format!("Connection to tcp://127.0.0.1:{port} failed"))
                || said.contains("Protocol 'http' not on whitelist"),
            "the playlist's fetch was not what stopped the converter: {said}"
        );
        let scratch = fixture.path().join("scratch");
        fs::create_dir(&scratch).unwrap();
        let error = decode(source.to_str().unwrap(), &scratch).unwrap_err();
        assert!(error.contains("could not be decoded"), "{error}");
        assert!(!scratch.join("image.rgba").exists());
        // Both converters have exited, and a connect completes its handshake
        // before it returns, so any connection either made is queued here.
        let accepted = listener.accept();
        assert!(
            matches!(&accepted, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "the converter connected: {accepted:?}"
        );
    }

    #[test]
    fn decoder_child() {
        let Ok(source) = std::env::var("SEEDDESK_IMAGE_TEST_SOURCE") else {
            return;
        };
        let scratch = std::env::var_os("SEEDDESK_IMAGE_TEST_SCRATCH").unwrap();
        run(&source, Path::new(&scratch));
    }
    #[test]
    fn a_blocked_source_reports_timeout_and_is_reaped_without_publishing() {
        let _serial = IMPORT_TEST.lock().unwrap();
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("blocked");
        let path = std::ffi::CString::new(source.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: path is a valid C string inside our isolated fixture.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let start = seeddesk_test_seal::hang_guard::now();
        let error = prepare_with_deadline(
            source.to_str().unwrap(),
            fixture.path(),
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(error.contains("could not be read within"));
        assert!(seeddesk_test_seal::hang_guard::since(start) < Duration::from_secs(5));
        assert!(!fixture.path().join("image.rgba").exists());
        assert!(
            stopping_reaped_within(Duration::from_secs(5)),
            "the stopped fixture reader must be reaped"
        );
    }

    #[test]
    fn imported_pixels_survive_original_deletion_and_bad_input_never_publishes() {
        let _serial = IMPORT_TEST.lock().unwrap();
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("picture.ppm");
        seeddesk_atomic_file::write(&source, b"P6\n2 1\n255\n\xff\0\0\0\xff\0").unwrap();
        let prepared = fixture.path().join("prepared");
        fs::create_dir(&prepared).unwrap();
        prepare(source.to_str().unwrap(), &prepared).unwrap();
        fs::remove_file(&source).unwrap();
        let image = Image::read(&prepared.join("image.rgba")).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.pixels, [255, 0, 0, 255, 0, 255, 0, 255]);
        for (name, contents) in [
            ("broken", b"not an image".as_slice()),
            ("empty", b"".as_slice()),
        ] {
            seeddesk_atomic_file::write(&source, contents).unwrap();
            let scratch = fixture.path().join(name);
            fs::create_dir(&scratch).unwrap();
            let error = prepare(source.to_str().unwrap(), &scratch).unwrap_err();
            assert!(!scratch.join("image.rgba").exists(), "{error}");
        }
        let missing = fixture.path().join("missing");
        fs::create_dir(&missing).unwrap();
        fs::remove_file(&source).unwrap();
        let error = prepare(source.to_str().unwrap(), &missing).unwrap_err();
        assert!(error.contains("could not be opened"), "{error}");
    }

    /// Guards against a race where a ticking poll briefly holding the reaping lock made imports
    /// fail with "still stopping" under heavy test load; imports now wait out the lock up to the
    /// stopping budget.
    #[test]
    fn an_import_waits_out_a_poll_that_holds_the_reaping_lock_for_a_moment() {
        let _serial = IMPORT_TEST.lock().unwrap();
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("picture.ppm");
        seeddesk_atomic_file::write(&source, b"P6\n1 1\n255\n\0\0\xff").unwrap();
        let prepared = fixture.path().join("prepared");
        fs::create_dir(&prepared).unwrap();
        let (held, holding) = std::sync::mpsc::channel();
        let reaping = REAPING.subscribe().unwrap();
        let poll = thread::spawn(move || {
            let guard = STOPPING.lock().unwrap();
            held.send(()).unwrap();
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
            assert!(
                seeddesk_wait::ready(&*reaping, seeddesk_wait::Interest::Readable, &|| {
                    seeddesk_test_seal::hang_guard::remaining(deadline)
                },)
                .unwrap()
            );
            drop(guard);
        });
        holding.recv().unwrap();
        assert!(
            !reap_stopping(),
            "the poll answers false while the lock is held"
        );
        prepare(source.to_str().unwrap(), &prepared).unwrap();
        poll.join().unwrap();
        let image = Image::read(&prepared.join("image.rgba")).unwrap();
        assert_eq!((image.width, image.height), (1, 1));

        let fixture_blocked = fixture.path().join("blocked");
        let path = std::ffi::CString::new(fixture_blocked.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: path is a valid C string inside our isolated fixture.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let timed_out = prepare_with_deadline(
            fixture_blocked.to_str().unwrap(),
            fixture.path(),
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(
            timed_out.contains("could not be read within"),
            "{timed_out}"
        );
        assert!(
            stopping_reaped_within(Duration::from_secs(5)),
            "the stopped fixture reader must be reaped"
        );
    }
}
