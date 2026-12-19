use super::super::session_brightness::{BrightnessWriter, LEDS};
use crate::desktop_protocol::{BrightnessControl, BrightnessKind, PowerOutcome};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::PathBuf,
};

/// Open only fixed attributes relative to the pinned kernel class directory,
/// for reading. The class entry may be a symlink; an attribute never may be.
fn attribute(directory: &File, name: &str) -> io::Result<File> {
    let name = CString::new(name).unwrap();
    let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    // SAFETY: a live directory fd and a NUL-terminated fixed attribute name.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a newly owned descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular LED attribute"));
    }
    Ok(file)
}

fn level(file: &mut File) -> io::Result<u32> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(65).read_to_end(&mut bytes)?;
    if bytes.len() > 64 {
        return Err(io::Error::other("oversized LED value"));
    }
    let value = std::str::from_utf8(&bytes)
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok());
    value.ok_or_else(|| io::Error::other("invalid LED value"))
}

fn identity(file: &File) -> io::Result<(u64, u64)> {
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

struct Keyboard {
    path: PathBuf,
    brightness: File,
    maximum: File,
    control: BrightnessControl,
}

impl Keyboard {
    fn open(path: PathBuf) -> io::Result<Self> {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !name.contains("kbd_backlight")
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_- .:".contains(&b))
        {
            return Err(io::Error::other("not a keyboard backlight"));
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)?;
        let mut brightness = attribute(&directory, "brightness")?;
        let mut maximum = attribute(&directory, "max_brightness")?;
        let maximum_level = level(&mut maximum)?;
        let current = level(&mut brightness)?;
        if maximum_level == 0 || current > maximum_level {
            return Err(io::Error::other("invalid keyboard brightness range"));
        }
        let (dev, ino) = identity(&directory)?;
        let (bdev, bino) = identity(&brightness)?;
        let (mdev, mino) = identity(&maximum)?;
        let control = BrightnessControl {
            id: format!("kbd:{dev}:{ino}:{bdev}:{bino}:{mdev}:{mino}:{maximum_level}"),
            name: name.into(),
            kind: BrightnessKind::Keyboard,
            level: current,
            maximum: maximum_level,
            // logind sets the level for the login; its answer to each write
            // says whether this light can be set.
            writable: true,
            output: None,
        };
        Ok(Self {
            path,
            brightness,
            maximum,
            control,
        })
    }

    /// Reopen the class entry only to check its identity. Every read still
    /// uses descriptors inside the original pinned device directory.
    fn revalidate(&mut self) -> io::Result<bool> {
        let live = Self::open(self.path.clone())?;
        Ok(live.control.id == self.control.id
            && level(&mut self.maximum)? == self.control.maximum
            && identity(&self.brightness)? == identity(&live.brightness)?)
    }

    fn write(
        &mut self,
        value: u32,
        writer: &mut dyn BrightnessWriter,
        active: impl FnOnce() -> bool,
    ) -> PowerOutcome {
        if !self.revalidate().unwrap_or(false) {
            return PowerOutcome::DeviceChanged;
        }
        if value > self.control.maximum {
            return PowerOutcome::Failed;
        }
        if !active() {
            return PowerOutcome::Unavailable;
        }
        // logind finds the light by its name. Check that the name still
        // leads to the pinned light immediately before asking for the write.
        if !self.revalidate().unwrap_or(false) {
            return PowerOutcome::DeviceChanged;
        }
        let written = writer.set(LEDS, &self.control.name, value);
        if written != PowerOutcome::Accepted {
            return written;
        }
        if !self.revalidate().unwrap_or(false) {
            return PowerOutcome::DeviceChanged;
        }
        match level(&mut self.brightness) {
            Ok(actual) if actual <= self.control.maximum => {
                self.control.level = actual;
                if actual == value {
                    PowerOutcome::Accepted
                } else {
                    PowerOutcome::Failed
                }
            }
            _ => PowerOutcome::Failed,
        }
    }
}

pub(super) struct KeyboardDevices {
    root: PathBuf,
    devices: Vec<Keyboard>,
}

impl KeyboardDevices {
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            devices: Vec::new(),
        }
    }

    pub(super) fn refresh(&mut self) {
        self.devices = fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .take(256)
            .filter_map(|entry| Keyboard::open(entry.ok()?.path()).ok())
            .collect();
        self.devices
            .sort_by(|a, b| a.control.name.cmp(&b.control.name));
        // Multiple class aliases cannot create two controls for one pinned LED.
        let mut identities = std::collections::BTreeSet::new();
        self.devices
            .retain(|device| identities.insert(device.control.id.clone()));
        self.devices.truncate(16);
    }

    pub(super) fn snapshot(&self) -> Vec<BrightnessControl> {
        self.devices
            .iter()
            .map(|device| device.control.clone())
            .collect()
    }

    pub(super) fn write(
        &mut self,
        id: &str,
        value: u32,
        writer: &mut dyn BrightnessWriter,
        active: impl FnOnce() -> bool,
    ) -> PowerOutcome {
        let result = self
            .devices
            .iter_mut()
            .find(|device| device.control.id == id)
            .map_or(PowerOutcome::DeviceChanged, |device| {
                device.write(value, writer, active)
            });
        self.refresh();
        result
    }
}
