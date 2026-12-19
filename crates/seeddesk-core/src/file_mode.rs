//! The permissions an ordinary save gives a new file, for files that are
//! written privately first and handed to the person only when complete.
use std::{fs, io};

/// Reads /proc/self/status instead of umask(2) because umask(2) mutates process-wide state and
/// races concurrent file creation.
pub fn umask() -> io::Result<u32> {
    umask_in(&fs::read_to_string("/proc/self/status")?)
}

fn umask_in(status: &str) -> io::Result<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Umask:"))
        .and_then(|value| u32::from_str_radix(value.trim(), 8).ok())
        .filter(|mask| mask & !0o777 == 0)
        .ok_or_else(|| io::Error::other("the process status names no file-creation mask"))
}

/// The mode a plain write gives a new file under this process's umask.
pub fn ordinary() -> io::Result<u32> {
    umask().map(ordinary_under)
}

pub const fn ordinary_under(umask: u32) -> u32 {
    0o666 & !umask
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    #[test]
    fn the_mask_is_read_from_the_process_status() {
        let status = "Name:\tseeddesk\nUmask:\t0027\nState:\tR (running)\n";
        assert_eq!(umask_in(status).unwrap(), 0o027);
        for refused in ["Name:\tseeddesk\n", "Umask:\t0x22\n", "Umask:\t01022\n"] {
            assert!(umask_in(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn the_ordinary_mode_is_what_a_plain_write_gets() {
        assert_eq!(ordinary_under(0o022), 0o644);
        assert_eq!(ordinary_under(0o077), 0o600);
        assert_eq!(ordinary_under(0o002), 0o664);
        // No test in this binary changes its own mask, so the kernel applies
        // the one just read to the plain write below.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("plain");
        drop(
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o666)
                .open(&path)
                .unwrap(),
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            ordinary().unwrap()
        );
    }
}
