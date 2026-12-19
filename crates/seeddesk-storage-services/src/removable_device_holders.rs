//! Deliberate, bounded account-only inspection after a safe busy refusal.
//! Reads procfs metadata, never a holder's file contents or filesystem metadata.

use seeddesk_core::removable_devices_protocol::{
    Attachment, HolderInspection, HolderReference, HolderVisibility, VolumeHolder, MAX_HOLDERS,
    MAX_HOLDER_DESCRIPTORS, MAX_HOLDER_NAME_BYTES, MAX_HOLDER_PROCESSES,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStringExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_METADATA: usize = 2 * 1024 * 1024;
const MAX_READ: usize = 64 * 1024;
const PARTIAL: &str = "Only accessible processes in your account were checked. Protected processes, other accounts, memory mappings and mount relationships that could not be confirmed are not covered. These references may explain the busy volume; this is not a complete list of blockers.";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mount {
    id: u64,
    device: (u32, u32),
    root: Vec<u8>,
    point: PathBuf,
    shared: Option<u64>,
    master: Option<u64>,
    propagate_from: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    namespace: u64,
    mount: Mount,
}

fn unescape(value: &[u8]) -> Option<Vec<u8>> {
    let mut result = Vec::new();
    let mut bytes = value.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            result.push(byte);
            continue;
        }
        let digits = [bytes.next()?, bytes.next()?, bytes.next()?];
        if digits.iter().any(|byte| !(b'0'..=b'7').contains(byte)) {
            return None;
        }
        let value = (digits[0] - b'0') as u16 * 64
            + (digits[1] - b'0') as u16 * 8
            + (digits[2] - b'0') as u16;
        result.push(u8::try_from(value).ok()?);
    }
    Some(result)
}

fn ascii_number<T: std::str::FromStr>(bytes: &[u8]) -> Option<T> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn mounts(bytes: &[u8]) -> Option<Vec<Mount>> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let fields = line
                .split(u8::is_ascii_whitespace)
                .filter(|field| !field.is_empty())
                .collect::<Vec<_>>();
            let separator = fields.iter().position(|field| *field == b"-")?;
            if separator < 6 || fields.len() < separator + 4 {
                return None;
            }
            let colon = fields[2].iter().position(|byte| *byte == b':')?;
            let mut mount = Mount {
                id: ascii_number(fields[0])?,
                device: (
                    ascii_number(&fields[2][..colon])?,
                    ascii_number(&fields[2][colon + 1..])?,
                ),
                root: unescape(fields[3])?,
                point: PathBuf::from(std::ffi::OsString::from_vec(unescape(fields[4])?)),
                shared: None,
                master: None,
                propagate_from: None,
            };
            for field in &fields[6..separator] {
                if let Some(value) = field.strip_prefix(b"shared:") {
                    mount.shared = Some(ascii_number(value)?);
                }
                if let Some(value) = field.strip_prefix(b"master:") {
                    mount.master = Some(ascii_number(value)?);
                }
                if let Some(value) = field.strip_prefix(b"propagate_from:") {
                    mount.propagate_from = Some(ascii_number(value)?);
                }
            }
            Some(mount)
        })
        .collect()
}

fn mount_id(bytes: &[u8]) -> Option<u64> {
    std::str::from_utf8(bytes)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:")?.trim().parse().ok())
}

fn process_identity(bytes: &[u8], pid: u32) -> Option<(u64, String)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let (prefix, body) = text.split_once('(')?;
    if prefix.trim().parse::<u32>().ok()? != pid {
        return None;
    }
    let (name, fields) = body.rsplit_once(')')?;
    let ticks = fields.split_ascii_whitespace().nth(19)?.parse().ok()?;
    let mut safe_name = String::new();
    for character in name.chars().filter(|character| !character.is_control()) {
        if safe_name.len() + character.len_utf8() > MAX_HOLDER_NAME_BYTES {
            break;
        }
        safe_name.push(character);
    }
    Some((ticks, safe_name))
}

type Ids = Box<dyn Iterator<Item = io::Result<u32>>>;
trait Source {
    fn processes(&self) -> io::Result<Ids>;
    fn descriptors(&self, pid: u32) -> io::Result<Ids>;
    fn uid(&self, pid: u32) -> io::Result<u32>;
    fn namespace(&self, pid: u32) -> io::Result<u64>;
    fn read(&self, pid: u32, leaf: &str, limit: usize) -> io::Result<Vec<u8>>;
    fn reference_mount(&self, pid: u32, leaf: &str, limit: usize) -> io::Result<(u64, usize)>;
    fn executable(&self, pid: u32) -> io::Result<PathBuf>;
}

struct Procfs;
fn read_limited(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other(
            "procfs metadata exceeded the inspection limit",
        ));
    }
    Ok(bytes)
}
fn ids(path: &Path) -> io::Result<Ids> {
    Ok(Box::new(fs::read_dir(path)?.filter_map(|entry| {
        match entry {
            Ok(entry) => entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok())
                .map(Ok),
            Err(error) => Some(Err(error)),
        }
    })))
}
impl Source for Procfs {
    fn processes(&self) -> io::Result<Ids> {
        ids(Path::new("/proc"))
    }
    fn descriptors(&self, pid: u32) -> io::Result<Ids> {
        ids(&PathBuf::from(format!("/proc/{pid}/fdinfo")))
    }
    fn uid(&self, pid: u32) -> io::Result<u32> {
        Ok(fs::metadata(format!("/proc/{pid}"))?.uid())
    }
    fn namespace(&self, pid: u32) -> io::Result<u64> {
        Ok(fs::metadata(format!("/proc/{pid}/ns/mnt"))?.ino())
    }
    fn read(&self, pid: u32, leaf: &str, limit: usize) -> io::Result<Vec<u8>> {
        read_limited(&PathBuf::from(format!("/proc/{pid}/{leaf}")), limit)
    }
    fn reference_mount(&self, pid: u32, leaf: &str, limit: usize) -> io::Result<(u64, usize)> {
        // O_PATH avoids I/O or stat on the target filesystem (e.g., hung remote mounts).
        let descriptor = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
            .open(format!("/proc/{pid}/{leaf}"))?;
        let bytes = read_limited(
            &PathBuf::from(format!("/proc/self/fdinfo/{}", descriptor.as_raw_fd())),
            limit,
        )?;
        mount_id(&bytes)
            .map(|mount| (mount, bytes.len()))
            .ok_or_else(|| io::Error::other("procfs did not identify the reference mount"))
    }
    fn executable(&self, pid: u32) -> io::Result<PathBuf> {
        fs::read_link(format!("/proc/{pid}/exe"))
    }
}

pub fn target(point: &Path, device: u64) -> io::Result<Target> {
    let parsed = mounts(&read_limited(Path::new("/proc/self/mountinfo"), MAX_READ)?)
        .ok_or_else(|| io::Error::other("The mounted volume could not be identified."))?;
    let device = (libc::major(device), libc::minor(device));
    let mut matching = parsed
        .into_iter()
        .filter(|mount| mount.point == point && mount.device == device);
    let mount = matching.next().ok_or_else(|| {
        io::Error::other("The volume is no longer mounted at the refused location.")
    })?;
    if matching.next().is_some() {
        return Err(io::Error::other(
            "The volume has ambiguous mount information.",
        ));
    }
    Ok(Target {
        namespace: fs::metadata("/proc/self/ns/mnt")?.ino(),
        mount,
    })
}

struct Budget<'a> {
    cancellation: &'a AtomicBool,
    bytes: usize,
    processes: u32,
    descriptors: u32,
    incomplete: bool,
}
impl Budget<'_> {
    fn stopped(&self) -> bool {
        self.cancellation.load(Ordering::Acquire) || self.bytes >= MAX_METADATA
    }
    fn read(&mut self, source: &impl Source, pid: u32, leaf: &str) -> Option<Vec<u8>> {
        if self.stopped() {
            self.incomplete = true;
            return None;
        }
        let limit = (MAX_METADATA - self.bytes).min(MAX_READ);
        match source.read(pid, leaf, limit) {
            Ok(bytes) if bytes.len() <= limit => {
                self.bytes += bytes.len();
                Some(bytes)
            }
            _ => {
                self.incomplete = true;
                self.bytes += limit;
                None
            }
        }
    }
}

fn associated(target: &Target, namespace: u64, mount: &Mount) -> bool {
    if mount.device != target.mount.device || mount.root != target.mount.root {
        return false;
    }
    if namespace == target.namespace {
        return mount.id == target.mount.id;
    }
    target.mount.shared.is_some_and(|group| {
        mount.shared == Some(group)
            || mount.master == Some(group)
            || mount.propagate_from == Some(group)
    })
}

pub fn inspect(
    target: &Target,
    volume: Attachment,
    query: u64,
    cancellation: &AtomicBool,
) -> HolderInspection {
    inspect_with(
        &Procfs,
        unsafe { libc::getuid() },
        target,
        volume,
        query,
        cancellation,
    )
}

fn inspect_with(
    source: &impl Source,
    uid: u32,
    target: &Target,
    volume: Attachment,
    query: u64,
    cancellation: &AtomicBool,
) -> HolderInspection {
    let mut budget = Budget {
        cancellation,
        bytes: 0,
        processes: 0,
        descriptors: 0,
        incomplete: false,
    };
    let mut holders = Vec::new();
    let mut namespaces = BTreeMap::<u64, BTreeSet<u64>>::new();
    if let Ok(processes) = source.processes() {
        for process in processes {
            if budget.stopped()
                || budget.processes >= MAX_HOLDER_PROCESSES
                || holders.len() >= MAX_HOLDERS
            {
                budget.incomplete = true;
                break;
            }
            budget.processes += 1;
            let Ok(pid) = process else {
                budget.incomplete = true;
                continue;
            };
            match source.uid(pid) {
                Ok(owner) if owner == uid => {}
                Ok(_) => continue,
                Err(_) => {
                    budget.incomplete = true;
                    continue;
                }
            }
            let Some(before) = budget
                .read(source, pid, "stat")
                .and_then(|bytes| process_identity(&bytes, pid))
            else {
                budget.incomplete = true;
                continue;
            };
            let Ok(namespace) = source.namespace(pid) else {
                budget.incomplete = true;
                continue;
            };
            if let std::collections::btree_map::Entry::Vacant(entry) = namespaces.entry(namespace) {
                let Some(mounts) = budget
                    .read(source, pid, "mountinfo")
                    .and_then(|bytes| mounts(&bytes))
                else {
                    budget.incomplete = true;
                    continue;
                };
                entry.insert(
                    mounts
                        .iter()
                        .filter(|mount| associated(target, namespace, mount))
                        .map(|mount| mount.id)
                        .collect(),
                );
            }
            let relevant = &namespaces[&namespace];
            if relevant.is_empty() {
                continue;
            }
            let mut references = BTreeSet::new();
            for (leaf, reference) in [
                ("cwd", HolderReference::WorkingDirectory),
                ("root", HolderReference::RootDirectory),
                ("exe", HolderReference::Executable),
            ] {
                if budget.stopped() {
                    budget.incomplete = true;
                    break;
                }
                let limit = (MAX_METADATA - budget.bytes).min(4096);
                match source.reference_mount(pid, leaf, limit) {
                    Ok((mount, bytes)) if bytes <= limit => {
                        budget.bytes += bytes;
                        if relevant.contains(&mount) {
                            references.insert(reference);
                        }
                    }
                    _ => {
                        budget.incomplete = true;
                        budget.bytes += limit;
                    }
                }
            }
            if let Ok(descriptors) = source.descriptors(pid) {
                for descriptor in descriptors {
                    if budget.stopped() || budget.descriptors >= MAX_HOLDER_DESCRIPTORS {
                        budget.incomplete = true;
                        break;
                    }
                    budget.descriptors += 1;
                    let Ok(descriptor) = descriptor else {
                        budget.incomplete = true;
                        continue;
                    };
                    if budget
                        .read(source, pid, &format!("fdinfo/{descriptor}"))
                        .and_then(|bytes| mount_id(&bytes))
                        .is_some_and(|mount| relevant.contains(&mount))
                    {
                        references.insert(HolderReference::OpenFile);
                    }
                }
            } else {
                budget.incomplete = true;
            }
            if references.is_empty() {
                continue;
            }
            let executable = if MAX_METADATA - budget.bytes >= 4096 && !budget.stopped() {
                budget.bytes += 4096;
                source.executable(pid).ok().filter(|path| {
                    path.is_absolute() && path.to_str().is_some() && path.as_os_str().len() <= 4096
                })
            } else {
                budget.incomplete = true;
                None
            };
            // A changing/exited process cannot donate its context to another PID.
            if source.uid(pid).ok() != Some(uid)
                || source.namespace(pid).ok() != Some(namespace)
                || budget
                    .read(source, pid, "stat")
                    .and_then(|bytes| process_identity(&bytes, pid))
                    .as_ref()
                    != Some(&before)
            {
                budget.incomplete = true;
                continue;
            }
            holders.push(VolumeHolder {
                pid,
                start_ticks: before.0,
                name: before.1,
                executable,
                references: references.into_iter().collect(),
            });
        }
    } else {
        budget.incomplete = true;
    }
    HolderInspection {
        volume,
        query,
        holders,
        visibility: if cancellation.load(Ordering::Acquire) {
            HolderVisibility::Cancelled
        } else {
            HolderVisibility::Partial {
                reason: if budget.incomplete {
                    format!(
                        "{PARTIAL} Some reads were unavailable or an inspection limit was reached."
                    )
                } else {
                    PARTIAL.into()
                },
            }
        },
        inspected_processes: budget.processes,
        inspected_descriptors: budget.descriptors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        processes: Vec<u32>,
        owners: BTreeMap<u32, u32>,
        namespaces: BTreeMap<u32, u64>,
        mountinfo: BTreeMap<u64, Vec<u8>>,
        references: BTreeMap<(u32, String), u64>,
        descriptors: u32,
        fd_mounts: BTreeMap<u32, u64>,
        replacement: Option<u32>,
        reads: RefCell<BTreeMap<u32, usize>>,
    }
    fn stat(pid: u32, ticks: u64) -> Vec<u8> {
        format!("{pid} (terminal (tab)) S {} {ticks}", ["0"; 18].join(" ")).into_bytes()
    }
    fn volume() -> Attachment {
        Attachment::new("11111111111111111111111111111111", "fixture", 1)
    }
    fn fixture() -> (Fake, Target) {
        let mut source = Fake {
            processes: vec![1],
            ..Fake::default()
        };
        source.mountinfo.insert(10, b"1 0 8:1 / /media/disk rw shared:7 - ext4 /dev/device rw\n2 0 8:1 / /other rw - ext4 /dev/device rw\n".to_vec());
        let target = Target {
            namespace: 10,
            mount: mounts(&source.mountinfo[&10]).unwrap().remove(0),
        };
        (source, target)
    }
    impl Source for Fake {
        fn processes(&self) -> io::Result<Ids> {
            Ok(Box::new(self.processes.clone().into_iter().map(Ok)))
        }
        fn descriptors(&self, _: u32) -> io::Result<Ids> {
            Ok(Box::new((0..self.descriptors).map(Ok)))
        }
        fn uid(&self, pid: u32) -> io::Result<u32> {
            Ok(*self.owners.get(&pid).unwrap_or(&1000))
        }
        fn namespace(&self, pid: u32) -> io::Result<u64> {
            Ok(*self.namespaces.get(&pid).unwrap_or(&10))
        }
        fn read(&self, pid: u32, leaf: &str, limit: usize) -> io::Result<Vec<u8>> {
            let bytes = if leaf == "stat" {
                let mut reads = self.reads.borrow_mut();
                let count = reads.entry(pid).or_default();
                *count += 1;
                stat(
                    pid,
                    if self.replacement == Some(pid) && *count > 1 {
                        9000
                    } else {
                        pid as u64 + 100
                    },
                )
            } else if leaf == "mountinfo" {
                self.mountinfo[&self.namespace(pid)?].clone()
            } else {
                format!("mnt_id:\t{}\n", self.fd_mounts.get(&pid).unwrap_or(&2)).into_bytes()
            };
            if bytes.len() > limit {
                return Err(io::Error::other("fixture limit"));
            }
            Ok(bytes)
        }
        fn reference_mount(&self, pid: u32, leaf: &str, _: usize) -> io::Result<(u64, usize)> {
            Ok((*self.references.get(&(pid, leaf.into())).unwrap_or(&2), 16))
        }
        fn executable(&self, _: u32) -> io::Result<PathBuf> {
            Ok("/usr/bin/fixture-terminal".into())
        }
    }

    #[test]
    fn account_holders_match_mount_identity_and_known_propagation_without_adopting_replaced_processes(
    ) {
        seeddesk_test_seal::seal_test!();
        let (mut source, target) = fixture();
        source.processes = vec![1, 2, 3, 4, 5, 6];
        source.owners.insert(2, 0);
        source.namespaces.extend([(4, 20), (5, 30)]);
        source.mountinfo.insert(
            20,
            b"9 0 8:1 / /different-name rw master:7 - ext4 /dev/device rw\n".to_vec(),
        );
        source.mountinfo.insert(
            30,
            b"1 0 8:1 /unrelated-root /media/disk rw master:7 - ext4 /dev/device rw\n".to_vec(),
        );
        for (pid, mount) in [(1, 1), (2, 1), (3, 2), (4, 9), (5, 1), (6, 1)] {
            source.references.insert((pid, "cwd".into()), mount);
        }
        source.replacement = Some(6);
        source.descriptors = 1;
        source.fd_mounts.insert(1, 1);
        source.references.insert((4, "exe".into()), 9);
        let result = inspect_with(&source, 1000, &target, volume(), 1, &AtomicBool::new(false));
        assert_eq!(
            result
                .holders
                .iter()
                .map(|holder| holder.pid)
                .collect::<Vec<_>>(),
            vec![1, 4]
        );
        assert_eq!(result.holders[0].name, "terminal (tab)");
        assert_eq!(
            result.holders[0].references,
            vec![HolderReference::WorkingDirectory, HolderReference::OpenFile]
        );
        assert!(result.holders[1]
            .references
            .contains(&HolderReference::Executable));
        assert_eq!(
            result.holders[0].executable.as_deref(),
            Some(Path::new("/usr/bin/fixture-terminal"))
        );
        assert!(
            matches!(result.visibility, HolderVisibility::Partial { ref reason } if reason.contains("other accounts") && reason.contains("memory mappings") && reason.contains("unavailable"))
        );
    }

    #[test]
    fn inspection_bounds_processes_descriptors_results_and_cancelled_work() {
        seeddesk_test_seal::seal_test!();
        let (mut source, target) = fixture();
        let cancel = AtomicBool::new(true);
        let result = inspect_with(&source, 1000, &target, volume(), 1, &cancel);
        assert_eq!(result.visibility, HolderVisibility::Cancelled);
        assert_eq!(result.inspected_processes, 0);
        assert!(result.holders.is_empty());
        source.processes = (1..=MAX_HOLDER_PROCESSES + 1).collect();
        source.owners = source.processes.iter().map(|pid| (*pid, 0)).collect();
        let result = inspect_with(&source, 1000, &target, volume(), 2, &AtomicBool::new(false));
        assert_eq!(result.inspected_processes, MAX_HOLDER_PROCESSES);
        source.processes = vec![1];
        source.owners.clear();
        source.descriptors = MAX_HOLDER_DESCRIPTORS + 1;
        let result = inspect_with(&source, 1000, &target, volume(), 3, &AtomicBool::new(false));
        assert_eq!(result.inspected_descriptors, MAX_HOLDER_DESCRIPTORS);
        assert!(
            matches!(result.visibility, HolderVisibility::Partial { ref reason } if reason.contains("limit"))
        );
        source.descriptors = 0;
        source.processes = (1..=MAX_HOLDERS as u32 + 1).collect();
        for pid in &source.processes {
            source.references.insert((*pid, "cwd".into()), 1);
        }
        let result = inspect_with(&source, 1000, &target, volume(), 4, &AtomicBool::new(false));
        assert_eq!(result.holders.len(), MAX_HOLDERS);
        assert!(
            matches!(result.visibility, HolderVisibility::Partial { ref reason } if reason.contains("limit"))
        );
    }

    #[test]
    fn procfs_parsing_keeps_exact_mounts_escaped_paths_and_process_start_identity() {
        seeddesk_test_seal::seal_test!();
        let mount = mounts(b"5 0 8:1 / /media/a\\040disk rw - ext4 /dev/node rw\n")
            .unwrap()
            .remove(0);
        assert_eq!(mount.point, Path::new("/media/a disk"));
        assert!(mounts(b"5 0 invalid / /media/a rw - ext4 /dev/node rw\n").is_none());
        assert_eq!(mount_id(b"pos: 0\nmnt_id:\t79\n"), Some(79));
        assert_eq!(
            process_identity(&stat(17, 200), 17),
            Some((200, "terminal (tab)".into()))
        );
        assert!(process_identity(&stat(17, 200), 18).is_none());
    }
}
