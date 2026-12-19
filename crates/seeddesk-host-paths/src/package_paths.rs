//! Native package state and tools, which the core and the test seal both
//! read. Mask-only entries preserve isolation on unsupported hosts.

#[derive(Clone, Copy, Debug)]
pub struct Database {
    pub path: &'static str,
    pub directory: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Program {
    pub path: &'static str,
    /// False for state-free tools (e.g. version comparison), left unmasked in seals.
    pub withhold: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct PackagePaths {
    pub id: &'static str,
    pub registered: bool,
    pub database: Option<Database>,
    pub update_watched_paths: &'static [&'static str],
    pub directories: &'static [&'static str],
    pub programs: &'static [Program],
}

impl PackagePaths {
    pub fn program(&self, name: &str) -> &'static str {
        self.programs
            .iter()
            .find(|program| program.path.rsplit('/').next() == Some(name))
            .expect("native backend tool must be declared in its path metadata")
            .path
    }
}

const fn withheld(path: &'static str) -> Program {
    Program {
        path,
        withhold: true,
    }
}

pub const DPKG: PackagePaths = PackagePaths {
    id: "dpkg",
    registered: true,
    database: Some(Database {
        path: "/var/lib/dpkg/status",
        directory: false,
    }),
    update_watched_paths: &["/var/lib/dpkg/status", "/var/lib/apt/lists"],
    directories: &[
        "/var/lib/apt",
        "/var/lib/dpkg",
        "/etc/apt",
        "/etc/dpkg",
        "/var/cache/apt",
    ],
    programs: &[
        withheld("/usr/bin/apt"),
        withheld("/usr/bin/apt-get"),
        withheld("/usr/bin/apt-cache"),
        withheld("/usr/bin/apt-mark"),
        withheld("/usr/bin/dpkg"),
        withheld("/usr/bin/dpkg-query"),
    ],
};

pub const PACMAN: PackagePaths = PackagePaths {
    id: "pacman",
    registered: true,
    database: Some(Database {
        path: "/var/lib/pacman/local",
        directory: true,
    }),
    update_watched_paths: &[
        "/var/lib/pacman/local",
        "/var/lib/pacman/sync",
        "/etc/pacman.conf",
        "/etc/pacman.d",
    ],
    directories: &["/var/lib/pacman", "/etc/pacman.d", "/var/cache/pacman"],
    programs: &[
        withheld("/usr/bin/pacman"),
        withheld("/usr/bin/pacman-conf"),
        withheld("/usr/bin/checkupdates"),
        Program {
            path: "/usr/bin/fakeroot",
            withhold: false,
        },
        Program {
            path: "/usr/bin/vercmp",
            withhold: false,
        },
    ],
};

/// Check the sqlite file, not its dir: seals leave masked directories in place empty.
pub const DNF: PackagePaths = PackagePaths {
    id: "dnf",
    registered: true,
    database: Some(Database {
        path: "/usr/lib/sysimage/rpm/rpmdb.sqlite",
        directory: false,
    }),
    update_watched_paths: &["/usr/lib/sysimage/rpm", "/var/cache/libdnf5"],
    directories: &[
        "/etc/dnf",
        "/var/lib/dnf",
        "/var/cache/dnf",
        "/var/cache/libdnf5",
        "/usr/lib/sysimage/libdnf5",
    ],
    programs: &[
        withheld("/usr/bin/rpm"),
        withheld("/usr/bin/dnf"),
        withheld("/usr/bin/dnf5"),
    ],
};

const PATHS: &[PackagePaths] = &[
    DPKG,
    PACMAN,
    DNF,
    PackagePaths {
        id: "rpm",
        registered: false,
        database: None,
        update_watched_paths: &[],
        directories: &["/var/lib/rpm", "/usr/lib/sysimage/rpm"],
        programs: &[],
    },
    PackagePaths {
        id: "zypp",
        registered: false,
        database: None,
        update_watched_paths: &[],
        directories: &["/etc/zypp", "/var/lib/zypp", "/var/cache/zypp"],
        programs: &[withheld("/usr/bin/zypper")],
    },
    PackagePaths {
        id: "packagekit",
        registered: false,
        database: None,
        update_watched_paths: &[],
        directories: &["/var/lib/PackageKit"],
        programs: &[withheld("/usr/bin/pkcon")],
    },
];

pub fn all() -> &'static [PackagePaths] {
    PATHS
}

pub fn lookup(id: &str) -> Option<&'static PackagePaths> {
    all().iter().find(|paths| paths.id == id)
}
