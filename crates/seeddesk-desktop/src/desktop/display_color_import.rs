//! One generation-owned worker. Input never opens profiles, joins an active
//! worker or performs store maintenance. Cancelled results cannot change prefs.
use super::*;
use seeddesk_core::color::{CompiledDisplayProfile, MAX_ICC_BYTES};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};

pub(super) const MAX_PROFILE_STORE_BYTES: u64 = MAX_DISPLAY_PROFILES as u64 * MAX_ICC_BYTES as u64;

#[derive(Clone)]
pub(super) enum ProfileWork {
    Import {
        path: PathBuf,
        retained: BTreeSet<String>,
    },
    Load {
        references: BTreeSet<String>,
    },
}
#[derive(Debug)]
pub(super) enum ProfileCompletion {
    Failed(String),
    Imported(Result<Box<CompiledDisplayProfile>, String>),
    Loaded(Vec<(String, Result<CompiledDisplayProfile, String>)>),
}

pub(super) struct ProfileJob {
    pub(super) token: u64,
    cancel: Arc<AtomicBool>,
    receiver: mpsc::Receiver<ProfileCompletion>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl ProfileJob {
    pub(super) fn start(token: u64, root: PathBuf, work: ProfileWork) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = cancel.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("display-profile".to_owned())
            .spawn(move || {
                let result = run_profile_work(&root, work, &stopped);
                if !stopped.load(Ordering::Acquire) {
                    let _ = sender.send(result);
                }
            })
            .map_err(|_| "SeedDesk could not start the profile reader. Try again.".to_owned())?;
        Ok(Self {
            token,
            cancel,
            receiver,
            thread: Some(thread),
        })
    }
    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub(super) fn finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(|thread| thread.is_finished())
    }
    pub(super) fn take(&mut self) -> Option<ProfileCompletion> {
        if !self.finished() {
            return None;
        }
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() && !self.cancel.load(Ordering::Acquire) {
                return Some(ProfileCompletion::Failed(
                    "The profile reader stopped unexpectedly. Import again.".to_owned(),
                ));
            }
        }
        if self.cancel.load(Ordering::Acquire) {
            return None;
        }
        Some(self.receiver.try_recv().unwrap_or_else(|_| {
            ProfileCompletion::Failed(
                "The profile reader stopped before returning a result. Import again.".to_owned(),
            )
        }))
    }
}
impl Drop for ProfileJob {
    fn drop(&mut self) {
        self.cancel();
        // Only join if finished so slow storage syscalls do not block UI teardown.
        if self.finished() {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

pub(super) fn run_profile_work(
    root: &Path,
    work: ProfileWork,
    cancel: &AtomicBool,
) -> ProfileCompletion {
    match work {
        ProfileWork::Import { path, retained } => ProfileCompletion::Imported((|| {
            let bytes = bounded_profile_read(&path, cancel)?;
            let compiled = CompiledDisplayProfile::from_icc(&bytes).map_err(|error| {
                    eprintln!("display_profile_not_used reason={error:#}");
                    "This profile cannot be used. Choose an ICC profile made for an RGB display (matrix/TRC).".to_owned()
                })?;
            if cancel.load(Ordering::Acquire) {
                return Err("Profile import cancelled.".to_owned());
            }
            retain_profile_bytes(root, &bytes, compiled.fingerprint(), &retained, cancel)?;
            Ok(Box::new(compiled))
        })()),
        ProfileWork::Load { references } => ProfileCompletion::Loaded(
            references
                .into_iter()
                .take(MAX_DISPLAY_PROFILES)
                .map(|reference| {
                    let result = (|| {
                        if !valid_color_fingerprint(&reference) {
                            return Err("The saved profile reference is damaged.".to_owned());
                        }
                        let bytes =
                            bounded_profile_read(&root.join(format!("{reference}.icc")), cancel)?;
                        let compiled = CompiledDisplayProfile::from_icc(&bytes).map_err(|_| {
                            "The saved profile is damaged or unsupported. Import it again."
                                .to_owned()
                        })?;
                        if compiled.fingerprint() != reference {
                            return Err(
                                "The saved profile bytes changed. Import it again.".to_owned()
                            );
                        }
                        Ok(compiled)
                    })();
                    (reference, result)
                })
                .collect(),
        ),
    }
}

pub(super) fn bounded_profile_read(path: &Path, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Profile import cancelled.".to_owned());
    }
    // O_NONBLOCK avoids blocking on FIFOs; validate regular file via fstat on the opened fd.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| "The profile could not be opened. Check the file and try again.".to_owned())?;
    let metadata = file
        .metadata()
        .map_err(|_| "The profile file could not be checked.".to_owned())?;
    if !metadata.is_file() {
        return Err("Choose a regular ICC file.".to_owned());
    }
    if metadata.len() > MAX_ICC_BYTES as u64 {
        return Err("This profile exceeds the supported 4 MiB ICC size.".to_owned());
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(MAX_ICC_BYTES));
    let mut chunk = [0u8; 16 * 1024];
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("Profile import cancelled.".to_owned());
        }
        let remaining = MAX_ICC_BYTES + 1 - bytes.len();
        let limit = remaining.min(chunk.len());
        let read = file
            .read(&mut chunk[..limit])
            .map_err(|_| "The profile could not be read completely. Try again.".to_owned())?;
        if read == 0 {
            break;
        }
        if bytes.len().saturating_add(read) > MAX_ICC_BYTES {
            return Err("This profile exceeds the supported 4 MiB ICC size.".to_owned());
        }
        bytes.try_reserve_exact(read).map_err(|_| {
            "There is not enough memory to read this profile. Try again later.".to_owned()
        })?;
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes)
}

fn retain_profile_bytes(
    root: &Path,
    bytes: &[u8],
    fingerprint: &str,
    retained: &BTreeSet<String>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|_| {
        "The profile store could not be opened. Check available storage.".to_owned()
    })?;
    // Only this owner's content-addressed files are managed. Unknown entries
    // are counted conservatively and never deleted.
    let entries =
        fs::read_dir(root).map_err(|_| "The profile store could not be read.".to_owned())?;
    let mut count = 0usize;
    let mut total = 0u64;
    let target_name = format!("{fingerprint}.icc");
    let mut existing = false;
    for entry in entries {
        if cancel.load(Ordering::Acquire) {
            return Err("Profile import cancelled.".to_owned());
        }
        let entry =
            entry.map_err(|_| "The profile store could not be read completely.".to_owned())?;
        let name = entry.file_name();
        let name = name.to_str().unwrap_or("");
        let metadata = entry
            .path()
            .symlink_metadata()
            .map_err(|_| "The profile store could not be checked.".to_owned())?;
        let owned = name
            .strip_suffix(".icc")
            .filter(|name| valid_color_fingerprint(name));
        if metadata.is_file()
            && owned.is_some_and(|name| !retained.contains(name))
            && name != target_name
        {
            fs::remove_file(entry.path()).map_err(|_| {
                "An unused profile could not be removed. Check the profile store.".to_owned()
            })?;
            continue;
        }
        count = count.saturating_add(1);
        total = total.saturating_add(metadata.len());
        if name == target_name {
            if !metadata.is_file() {
                return Err("The stored profile is not a regular file.".to_owned());
            }
            // Verify an existing asset once during import, never on a tick.
            let old = bounded_profile_read(&entry.path(), cancel)?;
            if old != bytes {
                return Err(
                    "The stored profile bytes changed. Remove that file before importing again."
                        .to_owned(),
                );
            }
            existing = true;
        }
    }
    if existing {
        return Ok(());
    }
    if count >= MAX_DISPLAY_PROFILES
        || total.saturating_add(bytes.len() as u64) > MAX_PROFILE_STORE_BYTES
    {
        return Err("The profile store holds up to eight profiles (32 MiB). Remove an unused assignment and import again.".to_owned());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("Profile import cancelled.".to_owned());
    }
    let mut stage = seeddesk_atomic_file::Replacing::create_with_parent_directories(
        root.join(target_name),
        None,
        true,
    )
    .map_err(|_| "The profile could not be saved. Check available storage.".to_owned())?;
    stage
        .write_all(bytes)
        .map_err(|_| "The profile could not be saved completely.".to_owned())?;
    if cancel.load(Ordering::Acquire) {
        return Err("Profile import cancelled.".to_owned());
    }
    stage
        .commit_synced()
        .map_err(|_| "The profile could not be saved safely. Check available storage.".to_owned())
}

#[cfg(test)]
impl ProfileJob {
    pub(super) fn join_for_test(&mut self) {
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                let (sender, receiver) = mpsc::sync_channel(1);
                sender
                    .send(ProfileCompletion::Failed(
                        "The profile reader stopped unexpectedly. Import again.".to_owned(),
                    ))
                    .unwrap();
                self.receiver = receiver;
            }
        }
    }
    pub(super) fn disconnected_for_test(token: u64) -> Self {
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(sender);
        Self {
            token,
            cancel: Arc::new(AtomicBool::new(false)),
            receiver,
            thread: None,
        }
    }
    pub(super) fn waiting_for_test(token: u64) -> (Self, mpsc::SyncSender<()>) {
        let (release, wait) = mpsc::sync_channel(1);
        let (sender, receiver) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = cancel.clone();
        let thread = std::thread::spawn(move || {
            let _ = wait.recv();
            if !stopped.load(Ordering::Acquire) {
                let _ = sender.send(ProfileCompletion::Loaded(Vec::new()));
            }
        });
        (
            Self {
                token,
                cancel,
                receiver,
                thread: Some(thread),
            },
            release,
        )
    }
}
