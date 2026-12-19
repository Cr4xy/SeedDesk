//! Descriptor-relative custody of one generated staging tree. Cleanup visits
//! only recorded objects; it never recursively follows a submitted pathname.
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Object {
    device: u64,
    inode: u64,
}
impl Object {
    pub fn of(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

fn observe(parent: &File, name: &CStr) -> io::Result<(Object, u32)> {
    // SAFETY: zeroed stat is filled for this retained directory and component.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: AT_SYMLINK_NOFOLLOW observes the entry itself, never its target.
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            &raw mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((
        Object {
            device: stat.st_dev,
            inode: stat.st_ino,
        },
        stat.st_mode & libc::S_IFMT,
    ))
}

pub fn open(parent: &File, name: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: name is one terminated component; openat returns a new owned fd.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: this fresh descriptor has exactly one Rust owner.
    Ok(unsafe { File::from_raw_fd(fd) })
}

struct Entry {
    parent: Arc<File>,
    name: CString,
    object: Object,
    kind: u32,
}
impl Entry {
    fn matches(&self) -> bool {
        observe(&self.parent, &self.name).is_ok_and(|value| value == (self.object, self.kind))
    }
    fn remove(&self) -> io::Result<()> {
        if !self.matches() {
            return Err(io::Error::other("The owned staging entry changed."));
        }
        // SAFETY: unlinkat removes only this recorded entry. A symlink swapped
        // after observation is unlinked, never followed. Same-account mutation
        // cannot be atomically excluded by this best-effort identity check.
        let result = unsafe {
            libc::unlinkat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                if self.kind == libc::S_IFDIR {
                    libc::AT_REMOVEDIR
                } else {
                    0
                },
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

pub struct Directory {
    root: Entry,
    directory: Arc<File>,
    path: PathBuf,
    entries: Vec<Entry>,
    retained: bool,
}
impl Directory {
    pub fn create(parent: Arc<File>, path: &Path) -> io::Result<Self> {
        let name = CString::new(format!("compose-{}", uuid::Uuid::new_v4().simple())).unwrap();
        // SAFETY: the random component is created only under this held parent.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let (object, kind) = observe(&parent, &name)?;
        let root = Entry {
            parent,
            name,
            object,
            kind,
        };
        let directory = match open(&root.parent, &root.name, libc::O_RDONLY | libc::O_DIRECTORY) {
            Ok(file) => file,
            Err(error) => {
                let _ = root.remove(); // Only an unchanged empty creation.
                return Err(error);
            }
        };
        if kind != libc::S_IFDIR || Object::of(&directory)? != object {
            return Err(io::Error::other(
                "The staging directory changed during creation.",
            ));
        }
        let path = path.join(OsStr::from_bytes(root.name.to_bytes()));
        Ok(Self {
            root,
            directory: Arc::new(directory),
            path,
            entries: vec![],
            retained: false,
        })
    }

    pub fn attachment(&mut self, index: usize, name: &[u8]) -> io::Result<(PathBuf, File)> {
        let folder = CString::new(index.to_string()).unwrap();
        // SAFETY: a generated index is a single new component.
        if unsafe { libc::mkdirat(self.directory.as_raw_fd(), folder.as_ptr(), 0o700) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let (object, kind) = observe(&self.directory, &folder)?;
        self.entries.push(Entry {
            parent: self.directory.clone(),
            name: folder.clone(),
            object,
            kind,
        });
        let parent = Arc::new(open(
            &self.directory,
            &folder,
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?);
        if kind != libc::S_IFDIR || Object::of(&parent)? != object {
            return Err(io::Error::other(
                "The staging folder changed during creation.",
            ));
        }
        let name = CString::new(name).map_err(|_| io::Error::other("Invalid staging basename."))?;
        let file = open(
            &parent,
            &name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )?;
        self.record(parent, name.clone(), &file)?;
        let path = self
            .path
            .join(index.to_string())
            .join(OsStr::from_bytes(name.to_bytes()));
        Ok((path, file))
    }

    pub fn create_receipt(&mut self) -> io::Result<File> {
        let name = c"receipt.json";
        let file = open(
            &self.directory,
            name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )?;
        self.record(self.directory.clone(), name.to_owned(), &file)?;
        Ok(file)
    }

    pub fn create_file_view(&mut self) -> io::Result<File> {
        let name = c"file-view.json";
        let file = open(
            &self.directory,
            name,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        )?;
        self.record(self.directory.clone(), name.to_owned(), &file)?;
        Ok(file)
    }

    fn record(&mut self, parent: Arc<File>, name: CString, file: &File) -> io::Result<()> {
        let object = Object::of(file)?;
        let kind = file.metadata()?.mode() & libc::S_IFMT;
        self.entries.push(Entry {
            parent,
            name,
            object,
            kind,
        });
        if !self.entries.last().unwrap().matches() {
            return Err(io::Error::other("The new staging file changed."));
        }
        Ok(())
    }

    pub fn revalidate(&self) -> io::Result<()> {
        if !self.root.matches() || self.entries.iter().any(|entry| !entry.matches()) {
            return Err(io::Error::other("An owned staging object changed."));
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn object(&self) -> Object {
        self.root.object
    }
    pub fn component(&self) -> &CStr {
        &self.root.name
    }
    pub fn parent_object(&self) -> io::Result<Object> {
        Object::of(&self.root.parent)
    }
    pub fn retain(&mut self) {
        self.retained = true;
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        if self.retained || !self.root.matches() {
            return;
        }
        for entry in self.entries.iter().rev() {
            // Unknown/replaced entries remain for session cleanup. Known peers
            // can still be removed, without walking any foreign tree.
            let _ = entry.remove();
        }
        let _ = self.root.remove();
    }
}
