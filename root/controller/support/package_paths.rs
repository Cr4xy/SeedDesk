//! Each native backend's package database and the tools the root uninstaller
//! runs.
use super::PackageDatabase;

#[derive(Clone, Copy, Debug)]
pub struct PackagePaths {
    pub database: PackageDatabase,
    pub programs: &'static [&'static str],
}

impl PackagePaths {
    pub fn program(&self, name: &str) -> &'static str {
        self.programs
            .iter()
            .find(|path| path.rsplit('/').next() == Some(name))
            .expect("native backend tool must be declared in its path metadata")
    }
}

pub const DPKG: PackagePaths = PackagePaths {
    database: PackageDatabase {
        path: "/var/lib/dpkg/status",
        directory: false,
    },
    programs: &["/usr/bin/apt-get", "/usr/bin/apt-mark"],
};

pub const PACMAN: PackagePaths = PackagePaths {
    database: PackageDatabase {
        path: "/var/lib/pacman/local",
        directory: true,
    },
    programs: &["/usr/bin/pacman", "/usr/bin/pacman-conf"],
};

/// Fedora's dnf over the rpm database. The sqlite file, rather than its
/// directory, is the evidence of the backend.
pub const DNF: PackagePaths = PackagePaths {
    database: PackageDatabase {
        path: "/usr/lib/sysimage/rpm/rpmdb.sqlite",
        directory: false,
    },
    programs: &["/usr/bin/rpm", "/usr/bin/dnf"],
};
