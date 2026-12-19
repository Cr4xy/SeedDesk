//! Facts about the system every SeedDesk program runs on: which owner no
//! process in a user namespace can become, the names the service manager, the
//! seat and the journal know SeedDesk by, fixed system programs, and the
//! identity of the lockfile the programs were built from.

/// Positive evidence for local disk scratch. Unknown, overlay, remote, FUSE
/// and RAM filesystems are unavailable; a familiar pathname proves nothing
/// about the storage underneath it.
pub fn is_writable_local_disk(kind: libc::c_long, read_only: bool) -> bool {
    // ext2/3/4, XFS, Btrfs, F2FS, ZFS.
    !read_only && [61267, 1481003842, 2435016766, 4076150800, 801189825].contains(&kind)
}

/// Inspect a retained directory, rather than resolving its name a second time.
pub fn require_writable_local_disk(directory: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: zeroed stat records are filled for this live descriptor.
    let mut filesystem: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: fstatfs writes only the supplied output record.
    if unsafe { libc::fstatfs(directory.as_raw_fd(), &raw mut filesystem) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: zeroed statvfs is filled for the same live descriptor.
    let mut flags: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: fstatvfs writes only the supplied output record.
    if unsafe { libc::fstatvfs(directory.as_raw_fd(), &raw mut flags) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if !is_writable_local_disk(filesystem.f_type, flags.f_flag & libc::ST_RDONLY != 0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Writable local disk scratch is unavailable.",
        ));
    }
    Ok(())
}

/// Treats the kernel overflow UID as immutable root when unmapped in this user namespace
/// (root-owned files read as overflowuid inside a sandbox).
pub fn owner_is_immutable_root(owner: u32) -> bool {
    owner_is_immutable_root_within(
        owner,
        kernel_overflow_uid(),
        std::fs::read_to_string("/proc/self/uid_map")
            .ok()
            .as_deref(),
    )
}

/// The decision itself, given the namespace's UID map and the kernel's
/// overflow UID. A map that cannot be read is `None` and trusts nothing but
/// root.
pub fn owner_is_immutable_root_within(owner: u32, overflow: u32, uid_map: Option<&str>) -> bool {
    if owner == 0 {
        return true;
    }
    match uid_map {
        Some(map) => owner == overflow && !uid_map_covers(map, overflow),
        None => false,
    }
}

/// The UID the kernel reports in place of an owner the calling user namespace
/// does not map. The compiled-in fallback is the kernel's own default, which
/// the initial namespace maps like every other UID.
pub fn kernel_overflow_uid() -> u32 {
    const DEFAULT_OVERFLOW_UID: u32 = 65534;
    std::fs::read_to_string("/proc/sys/kernel/overflowuid")
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_OVERFLOW_UID)
}

/// Uses u64 because /proc/self/uid_map's initial namespace row has count 4294967295.
pub fn uid_map_covers(map: &str, uid: u32) -> bool {
    map.lines().any(|row| {
        let mut fields = row.split_whitespace();
        let inside = fields.next().and_then(|field| field.parse::<u64>().ok());
        let _outside = fields.next();
        let count = fields.next().and_then(|field| field.parse::<u64>().ok());
        match (inside, count) {
            (Some(inside), Some(count)) => {
                let uid = u64::from(uid);
                uid >= inside && uid - inside < count
            }
            _ => false,
        }
    })
}

pub const VT_NUMBER: u8 = 9;
/// The physical seat the broker owns. A parallel graphical session used as a
/// return path must belong to this same seat, but may occupy any other VT.
pub const SEAT_NAME: &str = "seat0";
pub const SERVICE_NAME: &str = "seeddesk.service";
/// Journal SyslogIdentifier inherited by the session, X server, and apps, and selected by make
/// logs, crash reports, and Mutator journal snapshots. Root helpers running outside the session
/// must state this identity explicitly or their logs are missed by all three.
pub const SERVICE_JOURNAL_IDENTIFIER: &str = "seeddesk";
pub const BACKGROUND_WORK_SERVICE_NAME: &str = "seeddesk-background-work.service";
/// Broker's once-per-minute desktop cost metrics directory (docs/agents/reference/PERFORMANCE.md).
/// Deliberately world-readable without broker privileges or a running desktop, naming nothing the
/// user opened.
pub const PERFORMANCE_DIRECTORY: &str = crate::locations::PERFORMANCE_DIRECTORY;
pub const SYSTEMCTL_PATH: &str = "/usr/bin/systemctl";
pub const SYSTEMD_RUN_PATH: &str = "/usr/bin/systemd-run";

#[cfg(test)]
mod owner_tests {
    use super::{owner_is_immutable_root_within, uid_map_covers};

    /// SeedDesk runs trusted helpers in a single-UID user namespace where root-owned files report
    /// as the overflow UID. Root-ownership checks must treat unmapped overflow UIDs as root there,
    /// or none hold inside the sandbox.
    #[test]
    fn an_unmapped_owner_is_root_only_where_unmapped_is_what_it_means() {
        const INITIAL: &str = "         0          0 4294967295\n";
        const SANDBOXED: &str = "      1000          0          1\n";
        const CONTAINER: &str = "         0     100000      65536\n";

        // Outside a user namespace nothing changes: root only, and a file
        // genuinely owned by `nobody` stays untrusted because that namespace
        // maps 65534 like every other UID.
        assert!(owner_is_immutable_root_within(0, 65534, Some(INITIAL)));
        assert!(!owner_is_immutable_root_within(1000, 65534, Some(INITIAL)));
        assert!(!owner_is_immutable_root_within(65534, 65534, Some(INITIAL)));

        // Inside one, the same root-owned file reads as the unmapped overflow
        // UID and is trusted; one the caller's own UID owns is not.
        assert!(owner_is_immutable_root_within(
            65534,
            65534,
            Some(SANDBOXED)
        ));
        assert!(!owner_is_immutable_root_within(
            1000,
            65534,
            Some(SANDBOXED)
        ));

        // A namespace wide enough to map 65534 makes the overflow reading
        // ambiguous again, so only a literal root owner passes.
        assert!(owner_is_immutable_root_within(0, 65534, Some(CONTAINER)));
        assert!(!owner_is_immutable_root_within(
            65534,
            65534,
            Some(CONTAINER)
        ));

        // An unreadable map may not soften the decision.
        assert!(owner_is_immutable_root_within(0, 65534, None));
        assert!(!owner_is_immutable_root_within(65534, 65534, None));

        assert!(uid_map_covers(INITIAL, 0));
        assert!(uid_map_covers(INITIAL, u32::MAX - 1));
        assert!(!uid_map_covers(INITIAL, u32::MAX));
        assert!(uid_map_covers(SANDBOXED, 1000));
        assert!(!uid_map_covers(SANDBOXED, 65534));
        assert!(!uid_map_covers("", 0));
        assert!(!uid_map_covers("not a mapping\n", 0));
    }
}
