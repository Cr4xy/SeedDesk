//! A live process and its exact executable held across an admission query.
//! This proves continuity only; the broker still authenticates source/recipe,
//! ancestry and relay, and the caller separately checks the bus owner.
use anyhow::{ensure, Context, Result};
use seeddesk_core::process_facts::{self, ProcessReference};
use std::{
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
};

pub struct ProcessImage {
    process: ProcessReference,
    handle: seeddesk_wait::Process,
    executable: fs::File,
    stamp: ExecutableStamp,
}

#[derive(PartialEq, Eq)]
struct ExecutableStamp {
    device: u64,
    inode: u64,
    size: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl ExecutableStamp {
    fn read(metadata: &fs::Metadata) -> Result<Self> {
        ensure!(metadata.is_file(), "activation executable is unavailable");
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

impl ProcessImage {
    pub fn pin(process: ProcessReference) -> Result<Self> {
        ensure!(
            process.pid != 0 && process.start_ticks != 0,
            "invalid activation process"
        );
        let path = PathBuf::from(format!("/proc/{}", process.pid));
        ensure!(
            process_facts::reference(&path, process.pid)? == Some(process),
            "activation process changed"
        );
        let handle =
            seeddesk_wait::Process::pin(process.pid)?.context("activation process disappeared")?;
        ensure!(
            process_facts::reference(&path, process.pid)? == Some(process) && !handle.ended()?,
            "activation process changed while pinning"
        );
        // O_PATH follows this exact proc executable link and retains its inode
        // without reading content or trusting a pathname supplied by a client.
        let executable = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
            .open(path.join("exe"))?;
        let stamp = ExecutableStamp::read(&executable.metadata()?)?;
        let image = Self {
            process,
            handle,
            executable,
            stamp,
        };
        image.ensure_consistent()?;
        Ok(image)
    }

    pub fn ensure_consistent(&self) -> Result<()> {
        let path = PathBuf::from(format!("/proc/{}", self.process.pid));
        ensure!(
            process_facts::reference(&path, self.process.pid)? == Some(self.process)
                && !self.handle.ended()?,
            "activation process changed"
        );
        ensure!(
            ExecutableStamp::read(&self.executable.metadata()?)? == self.stamp
                && ExecutableStamp::read(&fs::metadata(path.join("exe"))?)? == self.stamp,
            "activation executable changed"
        );
        ensure!(
            process_facts::reference(&path, self.process.pid)? == Some(self.process)
                && !self.handle.ended()?,
            "activation process changed"
        );
        Ok(())
    }
}
