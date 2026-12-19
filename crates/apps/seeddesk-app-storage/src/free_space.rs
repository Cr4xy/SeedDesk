//! Pre-flight filesystem free-space check (`statvfs` for account-usable space) so apps refuse
//! oversized known-size writes before modifying or filling the disk instead of failing partway.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub total_inodes: u64,
    pub available_inodes: u64,
}

impl Reading {
    pub fn at(path: &Path) -> std::io::Result<Self> {
        rustix::fs::statvfs(path)
            .map(|statistics| Self::of(&statistics))
            .map_err(Into::into)
    }

    pub fn of(statistics: &rustix::fs::StatVfs) -> Self {
        Self::counted(
            if statistics.f_frsize == 0 {
                statistics.f_bsize
            } else {
                statistics.f_frsize
            },
            statistics.f_blocks,
            statistics.f_bavail,
            statistics.f_files,
            statistics.f_favail,
        )
    }

    pub fn counted(
        block: u64,
        blocks: u64,
        available_blocks: u64,
        inodes: u64,
        available_inodes: u64,
    ) -> Self {
        Self {
            total_bytes: blocks.saturating_mul(block),
            available_bytes: available_blocks.saturating_mul(block),
            total_inodes: inodes,
            available_inodes,
        }
    }

    /// Whether `needed` more bytes fit in what is free. A filesystem that
    /// states no size is not judged.
    pub fn holds(self, needed: u64) -> bool {
        self.total_bytes == 0 || needed <= self.available_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::Reading;

    #[test]
    fn a_write_fits_in_what_is_free_and_an_unsized_filesystem_is_not_judged() {
        let reading = Reading::counted(4096, 1000, 10, 0, 0);
        assert!(reading.holds(40_960));
        assert!(!reading.holds(40_961));
        assert!(Reading::counted(4096, 0, 0, 0, 0).holds(u64::MAX));
    }
}
