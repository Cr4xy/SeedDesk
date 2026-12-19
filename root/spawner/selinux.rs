//! The SELinux context a login gives the account's programs.
//!
//! systemd starts SeedDesk's login units in the service domain
//! (`unconfined_service_t` on Fedora), and the host `runuser` PAM stack the
//! console login opens has no `pam_selinux`, so without this the account's
//! programs would inherit that domain: rtkit, for one, refuses realtime
//! priority to it. Like `pam_selinux` (libselinux's `get_default_context`),
//! the supervisor's exec takes the account's default context for a local or
//! display-manager login: SELINUXTYPE from `config`, the account's SELinux
//! user and level from `seusers`, and the first context the policy accepts
//! from `contexts/users/<seuser>` or `contexts/default_contexts`. Nothing
//! happens on a host whose kernel has no SELinux.
use super::sys;
use std::{
    ffi::{CStr, CString},
    fs,
    io::{self, Write},
    os::fd::AsFd,
    path::Path,
};

const SELINUXFS: &str = "/sys/fs/selinux";
const SELINUX_MAGIC: u64 = 0xf97c_ff8c;
const CONFIGURATION: &str = "/etc/selinux";

/// The kind of login whose default context the account's programs take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    /// A local text login, as `login` (`local_login_t`) gives it.
    Console,
    /// A display manager's login (`xdm_t`).
    DisplayManager,
}

impl Login {
    fn from(self) -> (&'static str, &'static str) {
        match self {
            Login::Console => ("system_r", "local_login_t"),
            Login::DisplayManager => ("system_r", "xdm_t"),
        }
    }
}

/// The context for `user`'s programs, or None where SELinux is absent or no
/// context applies. Call it after the account's groups were joined.
pub fn account_context(user: &CStr, gid: u32, login: Login) -> Option<CString> {
    if !enabled() {
        return None;
    }
    let name = user.to_str().ok()?;
    let in_group = |group: &str| member_of(group, gid);
    match default_context(
        Path::new(CONFIGURATION),
        name,
        login.from(),
        &in_group,
        &kernel_accepts,
    ) {
        Ok(Some(context)) if may_enter(&context) => CString::new(context).ok(),
        Ok(Some(context)) => {
            // Asking first keeps a refusing policy from auditing a denial at
            // every login.
            eprintln!("seeddesk: SELinux does not let this login's programs enter {name}'s context {context}; they keep the service's domain");
            None
        }
        Ok(None) => {
            eprintln!("seeddesk: SELinux names no default context for {name}'s login; its programs keep the service's domain");
            None
        }
        Err(error) => {
            eprintln!("seeddesk: {name}'s default SELinux context could not be read ({error}); its programs keep the service's domain");
            None
        }
    }
}

fn enabled() -> bool {
    fs::File::open(SELINUXFS)
        .and_then(|directory| sys::file_system_type(directory.as_fd()))
        .is_ok_and(|kind| kind == SELINUX_MAGIC)
}

/// Whether the loaded policy accepts `context`, as security_check_context asks.
fn kernel_accepts(context: &str) -> bool {
    let mut bytes = context.as_bytes().to_vec();
    bytes.push(0);
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(Path::new(SELINUXFS).join("context"))
        .and_then(|mut file| file.write_all(&bytes))
        .is_ok()
}

/// Whether the policy lets this process's domain hand an exec `context`, as
/// security_compute_av answers through the kernel's access interface.
fn may_enter(context: &str) -> bool {
    let current = fs::read_to_string("/proc/thread-self/attr/current").unwrap_or_default();
    let current = current.trim_end_matches(['\0', '\n']);
    let read = |name: &str| -> Option<u32> {
        fs::read_to_string(Path::new(SELINUXFS).join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let (Some(class), Some(permission)) = (
        read("class/process/index"),
        read("class/process/perms/transition"),
    ) else {
        return false;
    };
    let mut access = match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(Path::new(SELINUXFS).join("access"))
    {
        Ok(access) => access,
        Err(_) => return false,
    };
    if access
        .write_all(format!("{current} {context} {class}").as_bytes())
        .is_err()
    {
        return false;
    }
    let mut reply = String::new();
    if std::io::Read::read_to_string(&mut access, &mut reply).is_err() {
        return false;
    }
    allows(&reply, permission)
}

/// Whether an access reply's allowed vector holds the 1-based `permission`.
fn allows(reply: &str, permission: u32) -> bool {
    reply
        .split_whitespace()
        .next()
        .and_then(|allowed| u64::from_str_radix(allowed, 16).ok())
        .is_some_and(|allowed| {
            (1..=32).contains(&permission) && allowed & (1 << (permission - 1)) != 0
        })
}

fn member_of(group: &str, gid: u32) -> bool {
    let Ok(name) = CString::new(group) else {
        return false;
    };
    let Some(wanted) = sys::group_id(&name) else {
        return false;
    };
    wanted == gid || sys::supplementary_groups().is_ok_and(|groups| groups.contains(&wanted))
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// The account's default context below the configuration directory `etc`,
/// for a login program running as `from` (role, type). `in_group` answers
/// `%group` lines of seusers; `valid` asks the policy about a candidate.
pub(crate) fn default_context(
    etc: &Path,
    user: &str,
    from: (&str, &str),
    in_group: &dyn Fn(&str) -> bool,
    valid: &dyn Fn(&str) -> bool,
) -> io::Result<Option<String>> {
    let policy_type = fs::read_to_string(etc.join("config"))?
        .lines()
        .find_map(|line| line.trim().strip_prefix("SELINUXTYPE="))
        .map(|value| value.trim().trim_matches('"').to_owned())
        .unwrap_or_else(|| "targeted".to_owned());
    if !safe_name(&policy_type) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe SELINUXTYPE",
        ));
    }
    let policy = etc.join(&policy_type);
    let mut by_name = None;
    let mut by_group = None;
    let mut by_default = None;
    for line in fs::read_to_string(policy.join("seusers"))?.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.splitn(3, ':');
        let (Some(name), Some(seuser)) = (fields.next(), fields.next()) else {
            continue;
        };
        let entry = (
            seuser.trim().to_owned(),
            fields.next().map(|level| level.trim().to_owned()),
        );
        if name == user {
            by_name.get_or_insert(entry);
        } else if name == "__default__" {
            by_default.get_or_insert(entry);
        } else if let Some(group) = name.strip_prefix('%')
            && by_group.is_none()
            && in_group(group)
        {
            by_group = Some(entry);
        }
    }
    let Some((seuser, level)) = by_name.or(by_group).or(by_default) else {
        return Ok(None);
    };
    if !safe_name(&seuser) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe SELinux user",
        ));
    }
    let contexts = policy.join("contexts");
    let own = contexts.join("users").join(&seuser);
    let table = match fs::read_to_string(&own) {
        Ok(table) => table,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::read_to_string(contexts.join("default_contexts"))?
        }
        Err(error) => return Err(error),
    };
    for line in table.lines() {
        let line = line.split('#').next().unwrap_or_default();
        let mut fields = line.split_whitespace();
        let Some(source) = fields.next() else {
            continue;
        };
        let mut parts = source.split(':');
        if (parts.next(), parts.next()) != (Some(from.0), Some(from.1)) {
            continue;
        }
        for candidate in fields {
            let mut parts = candidate.split(':');
            let (Some(role), Some(kind)) = (parts.next(), parts.next()) else {
                continue;
            };
            let context = match &level {
                Some(level) => format!("{seuser}:{role}:{kind}:{level}"),
                None => format!("{seuser}:{role}:{kind}"),
            };
            if valid(&context) {
                return Ok(Some(context));
            }
        }
        return Ok(None);
    }
    Ok(None)
}

/// Make this thread's next exec enter `context`. Only the thread itself may.
pub fn set_exec_context(context: &CStr) -> io::Result<()> {
    write_exec_attribute(context.to_bytes())
}

/// Let this thread's next exec keep its domain again.
pub fn clear_exec_context() -> io::Result<()> {
    write_exec_attribute(b"\n")
}

fn write_exec_attribute(value: &[u8]) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .open("/proc/thread-self/attr/exec")?
        .write_all(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const USERS: &str = "system_r:local_login_t:s0\tunconfined_r:unconfined_t:s0\n\
        system_r:xdm_t:s0\t\tunconfined_r:unconfined_t:s0\n";

    fn policy(seusers: &str, users: &[(&str, &str)], default_contexts: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        seeddesk_root_atomic_file::write(
            root.path().join("config"),
            "SELINUX=enforcing\nSELINUXTYPE=targeted\n",
        )
        .unwrap();
        let contexts = root.path().join("targeted/contexts/users");
        fs::create_dir_all(&contexts).unwrap();
        seeddesk_root_atomic_file::write(root.path().join("targeted/seusers"), seusers).unwrap();
        seeddesk_root_atomic_file::write(
            root.path().join("targeted/contexts/default_contexts"),
            default_contexts,
        )
        .unwrap();
        for (name, table) in users {
            seeddesk_root_atomic_file::write(contexts.join(name), table).unwrap();
        }
        root
    }

    fn context(
        root: &tempfile::TempDir,
        user: &str,
        login: Login,
        groups: &[&str],
        valid: &dyn Fn(&str) -> bool,
    ) -> Option<String> {
        default_context(
            root.path(),
            user,
            login.from(),
            &|group| groups.contains(&group),
            valid,
        )
        .unwrap()
    }

    #[test]
    fn fedoras_stock_policy_gives_a_login_unconfined_t_at_the_full_range() {
        let root = policy(
            "# Fedora 44 targeted\nroot:unconfined_u:s0-s0:c0.c1023\n__default__:unconfined_u:s0-s0:c0.c1023\n",
            &[("unconfined_u", USERS)],
            "system_r:local_login_t:s0\tuser_r:user_t:s0\n",
        );
        for login in [Login::Console, Login::DisplayManager] {
            assert_eq!(
                context(&root, "seedtest", login, &[], &|_| true).as_deref(),
                Some("unconfined_u:unconfined_r:unconfined_t:s0-s0:c0.c1023")
            );
        }
    }

    #[test]
    fn a_named_user_wins_over_its_group_and_the_group_over_the_default() {
        let root = policy(
            "__default__:unconfined_u:s0\n%wheel:staff_u:s0-s0:c0.c1023\nalice:user_u:s0\n",
            &[("unconfined_u", USERS)],
            "system_r:local_login_t:s0\tstaff_r:staff_t:s0 user_r:user_t:s0\n",
        );
        let any = |_: &str| true;
        assert_eq!(
            context(&root, "alice", Login::Console, &["wheel"], &any).as_deref(),
            Some("user_u:staff_r:staff_t:s0")
        );
        assert_eq!(
            context(&root, "bob", Login::Console, &["wheel"], &any).as_deref(),
            Some("staff_u:staff_r:staff_t:s0-s0:c0.c1023")
        );
        // A candidate the policy refuses gives way to the next.
        let no_staff = |candidate: &str| !candidate.contains("staff_t");
        assert_eq!(
            context(&root, "bob", Login::Console, &["wheel"], &no_staff).as_deref(),
            Some("staff_u:user_r:user_t:s0-s0:c0.c1023")
        );
        assert_eq!(
            context(&root, "carol", Login::Console, &[], &any).as_deref(),
            Some("unconfined_u:unconfined_r:unconfined_t:s0")
        );
        // No line for the login program, or no accepted candidate: no context.
        assert_eq!(
            context(&root, "bob", Login::DisplayManager, &["wheel"], &any),
            None
        );
        assert_eq!(
            context(&root, "carol", Login::Console, &[], &|_| false),
            None
        );
    }

    #[test]
    fn an_access_reply_allows_only_its_own_permission_bits() {
        // Fedora 44: process transition is permission 2; init_t may enter
        // unconfined_t, the service domain may not.
        assert!(allows("2 ffffffff 0 ffffffff 47 0", 2));
        assert!(!allows("fffffffd ffffffff 0 ffffffff 47 0", 2));
        assert!(
            !allows("ffffffff", 0) && !allows("ffffffff", 33) && !allows("", 2) && !allows("zz", 2)
        );
    }

    #[test]
    fn unsafe_names_and_a_missing_mapping_set_no_context() {
        let root = policy("__default__:../unconfined_u:s0\n", &[], "");
        assert!(default_context(
            root.path(),
            "seedtest",
            Login::Console.from(),
            &|_| false,
            &|_| true
        )
        .is_err());
        let root = policy("root:unconfined_u:s0\n", &[], "");
        assert_eq!(
            context(&root, "seedtest", Login::Console, &[], &|_| true),
            None
        );
        seeddesk_root_atomic_file::write(root.path().join("config"), "SELINUXTYPE=../targeted\n")
            .unwrap();
        assert!(default_context(
            root.path(),
            "root",
            Login::Console.from(),
            &|_| false,
            &|_| true
        )
        .is_err());
    }
}
