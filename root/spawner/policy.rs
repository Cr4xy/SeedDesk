//! Fixed installed account and adopted login; no identity comes from a request.
use super::{sys, wire::invalid};
use std::{
    ffi::{CStr, CString},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

pub const LOGIN_RECORD: &str = "/run/seeddesk/login-session";
/// The account's session supervisor, which root starts once per login.
pub const ACCOUNT_SESSION: &str = ".local/share/seeddesk/runtime/artifact/session/seeddesk-session";
/// Proof issued only after the kernel confirms the complete account drop.
/// Its private field prevents the caller stage from manufacturing this proof.
pub struct DroppedCredentials(());
pub struct Account {
    pub user: CString,
    pub uid: u32,
    pub gid: u32,
    pub scope: PathBuf,
}
pub fn protected(path: &Path) -> io::Result<fs::Metadata> {
    let m = fs::symlink_metadata(path)?;
    if !protected_facts(m.uid(), m.mode()) {
        return Err(invalid("unprotected installed spawner configuration"));
    }
    Ok(m)
}
fn protected_facts(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o022 == 0 && mode & 0o170000 != 0o120000
}
/// The installed account record's name and UID, without asking NSS.
fn configured_record() -> io::Result<(String, u32)> {
    // This deliberately has no general configuration language.
    let path = Path::new("/usr/lib/seeddesk/spawner/account-v1");
    protected(path)?;
    let body = read_configuration(path)?;
    let mut lines = body.lines();
    if lines.next() != Some("1") {
        return Err(invalid("unsupported spawner account version"));
    }
    let name = lines
        .next()
        .ok_or_else(|| invalid("missing installed account"))?;
    let uid: u32 = lines
        .next()
        .ok_or_else(|| invalid("missing installed uid"))?
        .parse()
        .map_err(|_| invalid("invalid installed uid"))?;
    if uid == 0 || lines.next().is_some() {
        return Err(invalid("invalid installed account"));
    }
    Ok((name.to_owned(), uid))
}
/// The installed desktop account's UID from its protected record alone. Boot
/// preparation runs before network account services, so it cannot ask NSS.
pub fn configured_uid() -> io::Result<u32> {
    Ok(configured_record()?.1)
}
impl Account {
    pub fn configured() -> io::Result<Self> {
        let (name, uid) = configured_record()?;
        let user = CString::new(name).map_err(|_| invalid("invalid account name"))?;
        let entry = unsafe { sys::getpwnam(user.as_ptr()) };
        if entry.is_null() || unsafe { (*entry).uid } != uid {
            return Err(invalid("installed account changed"));
        }
        let gid = unsafe { (*entry).gid };
        if unsafe { CStr::from_ptr((*entry).name) } != user.as_c_str() {
            return Err(invalid("NSS account mismatch"));
        }
        let reverse = unsafe { sys::getpwuid(uid) };
        if reverse.is_null() || unsafe { CStr::from_ptr((*reverse).name) } != user.as_c_str() {
            return Err(invalid("NSS reverse account mismatch"));
        }
        Ok(Self {
            user,
            uid,
            gid,
            scope: PathBuf::new(),
        })
    }
    pub fn installed() -> io::Result<Self> {
        let mut account = Self::configured()?;
        let scope = PathBuf::from(read_configuration(Path::new(LOGIN_RECORD))?.trim());
        account.adopt(scope)?;
        Ok(account)
    }
    pub fn adopt(&mut self, scope: PathBuf) -> io::Result<()> {
        if !valid_scope(self.uid, &scope) {
            return Err(invalid("invalid adopted login scope"));
        }
        protected(&scope)?;
        self.scope = scope;
        Ok(())
    }
    pub fn still_adopted(&self) -> io::Result<()> {
        let body = read_configuration(Path::new("/usr/lib/seeddesk/spawner/account-v1"))?;
        let fields: Vec<_> = body.lines().collect();
        if fields.len() != 3
            || fields[0] != "1"
            || fields[1].as_bytes() != self.user.as_bytes()
            || fields[2].parse::<u32>().ok() != Some(self.uid)
            || read_configuration(Path::new(LOGIN_RECORD))?.trim() != self.scope.to_str().unwrap()
        {
            return Err(invalid("the adopted login changed; restart the spawner"));
        }
        Ok(())
    }
    pub fn initialize_groups(&self) -> io::Result<()> {
        sys::init_groups(&self.user, self.gid)
    }
    pub fn drop_credentials(&self) -> io::Result<DroppedCredentials> {
        sys::set_all_gids(self.gid)?;
        sys::set_all_uids(self.uid)?;
        sys::capabilities(0)?;
        if sys::user_ids()? != [self.uid; 3] {
            return Err(invalid("incomplete uid drop"));
        }
        if sys::group_ids()? != [self.gid; 3] {
            return Err(invalid("incomplete gid drop"));
        }
        // setresuid clears effective/permitted capabilities. Clear ambient too,
        // without touching the bounding set or setting NoNewPrivileges.
        sys::clear_ambient_capabilities()?;
        Ok(DroppedCredentials(()))
    }
    pub fn launched_task(&self, pid: i32) -> io::Result<()> {
        // The guardian is this task's parent and has not reaped it. Even an
        // immediately exiting executable remains this same zombie identity.
        let body = fs::read_to_string(format!("/proc/{pid}/status"))?;
        for (key, expected) in [("Uid:", self.uid), ("Gid:", self.gid)] {
            let record = body
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .ok_or_else(|| invalid("launched task has no credential record"))?;
            let values: Vec<_> = record
                .split_whitespace()
                .take(3)
                .map(str::parse::<u32>)
                .collect::<Result<_, _>>()
                .map_err(|_| invalid("invalid launched task credentials"))?;
            if values != [expected; 3] {
                return Err(invalid("launched task did not drop all credentials"));
            }
        }
        let cgroups = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
        let path = cgroups
            .lines()
            .find_map(|l| l.strip_prefix("0::"))
            .ok_or_else(|| invalid("launched task has no unified cgroup"))?;
        let current = Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/'));
        if !current.starts_with(&self.scope) {
            return Err(invalid("launched task left the adopted login before exec"));
        }
        Ok(())
    }
    fn open_account_program(
        &self,
        _credentials: &DroppedCredentials,
        relative: &str,
    ) -> io::Result<OwnedFd> {
        let entry = unsafe { sys::getpwuid(self.uid) };
        if entry.is_null() {
            return Err(invalid("installed account has no NSS home"));
        }
        let entry = unsafe { &*entry };
        if unsafe { CStr::from_ptr(entry.name) } != self.user.as_c_str() {
            return Err(invalid("installed account NSS identity changed"));
        }
        let home = Path::new(std::ffi::OsStr::from_bytes(
            unsafe { CStr::from_ptr(entry.directory) }.to_bytes(),
        ));
        let path = account_program_path(home, relative)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(sys::O_CLOEXEC)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid("the account's program is not a regular executable"));
        }
        Ok(file.into())
    }
    /// The supervisor's program, opened only after the complete credential
    /// drop. NSS chooses the installed account's home; no caller supplies it.
    pub fn open_account_session(&self, credentials: &DroppedCredentials) -> io::Result<OwnedFd> {
        self.open_account_program(credentials, ACCOUNT_SESSION)
    }
    pub fn destination(&self, fd: &OwnedFd) -> io::Result<()> {
        // Reject foreign superblocks from cached descriptor metadata before
        // fstatfs: FUSE statfs itself could otherwise call an account daemon.
        let received = sys::metadata(fd.as_raw_fd())?;
        if !received.is_dir()
            || received.uid() != 0
            || received.dev() != fs::metadata("/sys/fs/cgroup")?.dev()
        {
            return Err(invalid("destination is not a root-owned cgroup directory"));
        }
        if sys::file_system_type(fd.as_fd())? != 0x63677270 {
            return Err(invalid("destination is not cgroup2"));
        }
        let path = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
        if !allowed_destination(&self.scope, &path) {
            return Err(invalid(
                "destination is outside the adopted login launch groups",
            ));
        }
        let current = open_directory(&path)?;
        let now = File::from(current).metadata()?;
        if (received.dev(), received.ino()) != (now.dev(), now.ino()) {
            return Err(invalid("destination cgroup was replaced"));
        }
        Ok(())
    }
}

fn account_program_path(home: &Path, relative: &str) -> io::Result<PathBuf> {
    if !home.is_absolute() {
        return Err(invalid("installed account NSS home is not absolute"));
    }
    Ok(home.join(relative))
}
fn read_configuration(path: &Path) -> io::Result<String> {
    if path == Path::new(LOGIN_RECORD) {
        let parent = path
            .parent()
            .ok_or_else(|| invalid("login record has no parent"))?;
        if !super::runtime::protected_directory(&protected(parent)?) {
            return Err(invalid("unprotected login record parent"));
        }
    }
    let metadata = protected(path)?;
    if !metadata.is_file() || metadata.len() > 1024 {
        return Err(invalid("invalid installed account record"));
    }
    let mut body = String::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC)
        .open(path)?
        .take(1025)
        .read_to_string(&mut body)?;
    if body.len() > 1024 {
        return Err(invalid("oversized installed account record"));
    }
    Ok(body)
}
pub fn valid_scope(uid: u32, scope: &Path) -> bool {
    let parent = PathBuf::from(format!("/sys/fs/cgroup/user.slice/user-{uid}.slice"));
    scope.parent() == Some(parent.as_path())
        && scope
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("session-"))
            .and_then(|n| n.strip_suffix(".scope"))
            .is_some_and(|n| {
                !n.is_empty() && n.len() <= 64 && n.bytes().all(|c| c.is_ascii_alphanumeric())
            })
}
/// The part of the login the account arranges itself, by the kernel's
/// delegation recipe: the directory and its `cgroup.procs`, `cgroup.threads`,
/// `cgroup.subtree_control` and `cgroup.kill` belong to the account. With the
/// broker below it, the broker and the launch groups it makes there share an
/// account-owned common ancestor, which is what moving a process between
/// them, or starting one directly in a group, requires.
///
/// A login whose broker group is protected from memory reclaim keeps
/// `cgroup.subtree_control` root's: the memory control it enables there is
/// what lets the broker group hold its protection, and also what stops the
/// service manager from withdrawing memory control from the scope above.
pub const DELEGATED_GROUP: &CStr = c"seeddesk";
const DELEGATED_FILES: [&CStr; 4] = [
    c"cgroup.procs",
    c"cgroup.threads",
    c"cgroup.subtree_control",
    c"cgroup.kill",
];
/// The broker's fixed group in the delegated part: the broker, its desktop
/// generations and helpers start there. In a protected login root makes it,
/// so its `memory.min` and `memory.low` stay root's, and hands the account
/// only what starting, moving and ending its programs needs.
pub const BROKER_GROUP: &CStr = c"seeddesk-generation";
const BROKER_GROUP_ACCOUNT_FILES: [&CStr; 3] = [c"cgroup.procs", c"cgroup.threads", c"cgroup.kill"];
/// Which of the delegated group's files become the account's.
fn delegated_files(protected: bool) -> impl Iterator<Item = &'static CStr> {
    DELEGATED_FILES
        .into_iter()
        .filter(move |file| !protected || *file != c"cgroup.subtree_control")
}

fn broker_group_path(scope: &Path) -> PathBuf {
    scope
        .join(std::ffi::OsStr::from_bytes(DELEGATED_GROUP.to_bytes()))
        .join(std::ffi::OsStr::from_bytes(BROKER_GROUP.to_bytes()))
}

/// Open (creating when absent) one group directly below `parent`, refusing
/// anything that is not a cgroup2 directory `owner` accepts.
fn child_group(
    parent: &OwnedFd,
    name: &CStr,
    owner: impl Fn(&sys::Metadata) -> bool,
) -> io::Result<OwnedFd> {
    let path = fd_path(parent).join(std::ffi::OsStr::from_bytes(name.to_bytes()));
    match fs::DirBuilder::new().create(&path) {
        // The unit's strict umask must not hide a new group's files from the
        // account; an existing group's permissions are never repaired.
        Ok(()) => fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let fd = sys::open_at(
        parent.as_fd(),
        name,
        sys::O_PATH | sys::O_DIRECTORY | sys::O_NOFOLLOW | sys::O_CLOEXEC,
        0,
    )?;
    let metadata = sys::metadata(fd.as_raw_fd())?;
    if !metadata.is_dir()
        || metadata.dev() != fs::metadata("/sys/fs/cgroup")?.dev()
        || sys::file_system_type(fd.as_fd())? != 0x63677270
        || !owner(&metadata)
    {
        return Err(invalid("a login control group is not the fixed recipe's"));
    }
    Ok(fd)
}

impl Account {}
const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
/// The supervisor's group in the delegated part. It is root's own, so no
/// account program can join it, yet the supervisor can start the broker in
/// a group the account made beside it: their common ancestor is the
/// account's.
pub const SUPERVISOR_GROUP: &CStr = c"supervisor";
/// The session guard's group: root's own, directly in the login scope, so the
/// guard outlives the unit that started it and no account program can end it.
pub const GUARD_GROUP: &CStr = c"seeddesk-guard";

/// The group the processes standing directly in a protected login's scope
/// move to: the login's PAM leader and, for a display manager's login, its
/// session program. Root's own, directly in the scope; a scope that gives its
/// children memory control may hold no process of its own.
pub const LEADER_GROUP: &CStr = c"login-leader";

/// The groups one login's preparation starts its programs in.
pub struct LoginGroups {
    pub supervisor: OwnedFd,
    pub guard: OwnedFd,
}

fn root_only(metadata: &sys::Metadata) -> bool {
    metadata.uid() == 0 && metadata.mode() & 0o022 == 0
}

impl Account {
    /// Delegate the account's part of its login and return the supervisor's
    /// and the guard's fixed groups. Each exists once per login. A
    /// `protected` login also gets root's broker group.
    pub fn login_groups(&self, protected: bool) -> io::Result<LoginGroups> {
        let scope = open_directory(&self.scope)?;
        self.destination(&scope)?;
        let delegated = self.delegated(&scope, protected)?;
        let supervisor = child_group(&delegated, SUPERVISOR_GROUP, root_only)?;
        let guard = child_group(&scope, GUARD_GROUP, root_only)?;
        if protected {
            let broker = child_group(&delegated, BROKER_GROUP, root_only)?;
            for file in BROKER_GROUP_ACCOUNT_FILES {
                sys::chown_at(
                    broker.as_fd(),
                    file,
                    self.uid,
                    self.gid,
                    AT_SYMLINK_NOFOLLOW,
                )?;
            }
        }
        Ok(LoginGroups { supervisor, guard })
    }
    /// The protected login's root-owned `login-leader` group, made when absent.
    pub fn leader_group(&self) -> io::Result<OwnedFd> {
        let scope = open_directory(&self.scope)?;
        self.destination(&scope)?;
        child_group(&scope, LEADER_GROUP, root_only)
    }
    fn delegated(&self, scope: &OwnedFd, protected: bool) -> io::Result<OwnedFd> {
        let delegated = child_group(scope, DELEGATED_GROUP, |metadata| {
            metadata.uid() == 0 || metadata.uid() == self.uid
        })?;
        sys::chown_at(
            scope.as_fd(),
            DELEGATED_GROUP,
            self.uid,
            self.gid,
            AT_SYMLINK_NOFOLLOW,
        )?;
        for file in delegated_files(protected) {
            sys::chown_at(
                delegated.as_fd(),
                file,
                self.uid,
                self.gid,
                AT_SYMLINK_NOFOLLOW,
            )?;
        }
        Ok(delegated)
    }
}

pub fn allowed_destination(scope: &Path, path: &Path) -> bool {
    if path == scope || path == broker_group_path(scope) {
        return true;
    }
    let parent = scope.join("seeddesk-applications");
    if path.parent() != Some(parent.as_path()) {
        return false;
    }
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("launch-"))
        .is_some_and(|n| !n.is_empty() && n.len() <= 20 && n.bytes().all(|c| c.is_ascii_digit()))
}
pub fn open_directory(path: &Path) -> io::Result<OwnedFd> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_PATH | sys::O_DIRECTORY | sys::O_NOFOLLOW | sys::O_CLOEXEC)
        .open(path)?
        .into())
}
pub fn cpath(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| invalid("path contains NUL"))
}
pub fn fd_path(fd: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_record_refuses_other_owners_and_account_write_access() {
        assert!(protected_facts(0, 0o100644));
        for (uid, mode) in [
            (1000, 0o100644),
            (0, 0o100664),
            (0, 0o100666),
            (0, 0o120777),
        ] {
            assert!(!protected_facts(uid, mode));
        }
    }
    #[test]
    fn a_protected_login_keeps_its_controller_choice_root_s() {
        let all: Vec<_> = delegated_files(false).collect();
        assert_eq!(all, DELEGATED_FILES);
        let protected: Vec<_> = delegated_files(true).collect();
        assert_eq!(
            protected,
            [c"cgroup.procs", c"cgroup.threads", c"cgroup.kill"]
        );
        // The broker group's limits never become the account's.
        for file in BROKER_GROUP_ACCOUNT_FILES {
            assert!(!file.to_bytes().starts_with(b"memory."));
            assert_ne!(file, c"cgroup.subtree_control");
        }
    }
    #[test]
    fn ordinary_directory_descriptor_cannot_select_a_destination() {
        let account = Account {
            user: CString::new("fixture").unwrap(),
            uid: 1000,
            gid: 1000,
            scope: PathBuf::from("/sys/fs/cgroup/user.slice/user-1000.slice/session-1.scope"),
        };
        let descriptor = open_directory(Path::new("/tmp")).unwrap();
        assert!(account.destination(&descriptor).is_err());
    }
    #[test]
    fn destinations_are_exact_login_or_generated_immediate_children() {
        let scope = Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/session-42.scope");
        assert!(allowed_destination(scope, scope));
        assert!(allowed_destination(
            scope,
            &scope.join("seeddesk-applications/launch-123")
        ));
        assert!(allowed_destination(
            scope,
            &scope.join("seeddesk/seeddesk-generation")
        ));
        for tail in [
            "seeddesk",
            "seeddesk/other",
            "seeddesk/seeddesk-generation/child",
            "seeddesk-generation",
        ] {
            assert!(!allowed_destination(scope, &scope.join(tail)), "{tail}");
        }
        for tail in [
            "seeddesk-applications",
            "seeddesk-applications/launch-",
            "seeddesk-applications/launch-4/child",
            "seeddesk-applications/other-4",
            "seeddesk-applications/launch-1.scope",
            "seeddesk-applications/launch-../other",
        ] {
            assert!(!allowed_destination(scope, &scope.join(tail)), "{tail}");
        }
        assert!(!allowed_destination(
            scope,
            Path::new("/sys/fs/cgroup/system.slice/seeddesk-spawner.service")
        ));
    }
}
