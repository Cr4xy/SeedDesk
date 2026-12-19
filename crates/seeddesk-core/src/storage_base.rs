//! Who may write to a worktree storage base. The Mutator keeps chats' worktrees
//! and private payloads below one, so nobody but the account and root may be
//! able to replace what is kept there. SDScheduler applies the same rule to
//! the same Settings entries in `sdscheduler/src/config.cpp`.
use std::{
    ffi::{CStr, CString},
    fmt, io,
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::{Mutex, PoisonError},
};

const FIX: &str = "Under Settings, Worktree storage, remove it or choose another folder.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BasePermissionProblem {
    EveryoneCanWrite,
    /// The account's own folder, which its group or its access control list
    /// lets another account write to.
    OthersCanWrite,
    RootOwnedOthersCanWrite,
    OtherAccount,
}

impl fmt::Display for BasePermissionProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let problem = match self {
            Self::EveryoneCanWrite => "everyone can write to it; run chmod o-w on it.",
            Self::OthersCanWrite => {
                "other accounts can write to it through its group or its access control list; run chmod g-w or chmod +t on it."
            }
            Self::RootOwnedOthersCanWrite => {
                "it belongs to root but others can write to it; run chmod go-w on it."
            }
            Self::OtherAccount => "it belongs to another account.",
        };
        write!(formatter, "{problem} {FIX}")
    }
}

impl std::error::Error for BasePermissionProblem {}

/// Return why a storage base is untrusted, or `None`: account-owned allows group-write only if
/// sticky or `group_is_private` (Ubuntu/Mint umask makes new dirs group-writable for private
/// groups); root-owned must be root-writable only.
/// `group_is_private` (answered via `group_write_is_private`) is called only when needed.
pub fn permission_problem(
    owner_uid: u32,
    mode: u32,
    account_uid: u32,
    group_is_private: impl FnOnce() -> bool,
) -> Option<BasePermissionProblem> {
    if owner_uid == account_uid {
        if mode & 0o002 != 0 {
            return Some(BasePermissionProblem::EveryoneCanWrite);
        }
        if mode & 0o020 != 0 && mode & 0o1000 == 0 && !group_is_private() {
            return Some(BasePermissionProblem::OthersCanWrite);
        }
        return None;
    }
    if owner_uid == 0 {
        return (mode & 0o022 != 0).then_some(BasePermissionProblem::RootOwnedOthersCanWrite);
    }
    Some(BasePermissionProblem::OtherAccount)
}

/// With an ACL, group mode bits act as the ACL mask and enable named write entries.
pub fn group_write_is_private(path: &Path, gid: u32, uid: u32) -> bool {
    !access_acl_grants_named_write(path, gid, uid) && group_is_private_to_account(gid, uid)
}

/// The most an access control list may hold before it counts as unreadable.
const MAX_ACL_BYTES: usize = 64 * 1024;
const ACL_VERSION: u32 = 2;
const ACL_ENTRY_BYTES: usize = 8;
const ACL_USER: u16 = 0x02;
const ACL_GROUP: u16 = 0x08;
const ACL_WRITE: u16 = 0x02;

/// Whether the access control list at `path` names an account other than `uid`
/// or a group other than `gid` with write. A list that cannot be read counts
/// as naming one; a folder without a list names none.
fn access_acl_grants_named_write(path: &Path, gid: u32, uid: u32) -> bool {
    match read_access_acl(path) {
        Ok(Some(acl)) => acl_grants_named_write(&acl, gid, uid),
        Ok(None) => false,
        Err(_) => true,
    }
}

fn read_access_acl(path: &Path) -> io::Result<Option<Vec<u8>>> {
    const NAME: &CStr = c"system.posix_acl_access";
    let path = CString::new(path.as_os_str().as_bytes())?;
    let read = |buffer: &mut [u8]| -> io::Result<Option<usize>> {
        // SAFETY: both strings are null-terminated and the kernel writes at
        // most `buffer.len()` bytes; length zero only asks for the size.
        let length = unsafe {
            libc::lgetxattr(
                path.as_ptr(),
                NAME.as_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if length >= 0 {
            return Ok(Some(length as usize));
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(None),
            _ => Err(error),
        }
    };
    let Some(size) = read(&mut [])? else {
        return Ok(None);
    };
    if size > MAX_ACL_BYTES {
        return Err(io::Error::other("access control list is too large"));
    }
    let mut acl = vec![0u8; size];
    // A list which disappeared since its size was asked has no entries left.
    let Some(length) = read(&mut acl)? else {
        return Ok(None);
    };
    acl.truncate(length);
    Ok(Some(acl))
}

/// Decode the kernel's POSIX ACL encoding (`linux/posix_acl_xattr.h`: LE version followed by tag,
/// permissions, and uid/gid entries).
/// Any invalid or unexpected encoding counts as granting write.
fn acl_grants_named_write(acl: &[u8], gid: u32, uid: u32) -> bool {
    let Some((version, entries)) = acl.split_first_chunk::<4>() else {
        return true;
    };
    let (entries, rest) = entries.as_chunks::<ACL_ENTRY_BYTES>();
    if u32::from_le_bytes(*version) != ACL_VERSION || !rest.is_empty() {
        return true;
    }
    entries.iter().any(|entry| {
        let tag = u16::from_le_bytes([entry[0], entry[1]]);
        let permissions = u16::from_le_bytes([entry[2], entry[3]]);
        let id = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
        let names_another = (tag == ACL_USER && id != uid) || (tag == ACL_GROUP && id != gid);
        names_another && permissions & ACL_WRITE != 0
    })
}

/// Whether `gid` is the account's own private group: its primary group, with
/// no member but the account and no other account that has it as its primary
/// group. Anything that cannot be confirmed through NSS counts as shared.
pub fn group_is_private_to_account(gid: u32, uid: u32) -> bool {
    let Some((primary, name)) = account_primary_group(uid) else {
        return false;
    };
    primary == gid && group_members_are_only(gid, &name) && no_other_account_has_primary(gid, uid)
}

fn with_buffer<T>(mut lookup: impl FnMut(&mut [u8]) -> (i32, Option<T>)) -> Option<T> {
    let mut size = 16 * 1024;
    loop {
        let mut buffer = vec![0u8; size];
        match lookup(&mut buffer) {
            (libc::ERANGE, _) if size < 1 << 20 => size *= 2,
            (0, found) => return found,
            _ => return None,
        }
    }
}

fn account_primary_group(uid: u32) -> Option<(u32, Vec<u8>)> {
    with_buffer(|buffer| {
        let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: getpwuid_r writes into the supplied record and buffer.
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status != 0 || result.is_null() {
            return (status, None);
        }
        // SAFETY: a successful lookup initialized the record; its strings live in `buffer`.
        let record = unsafe { record.assume_init() };
        if record.pw_name.is_null() {
            return (0, None);
        }
        let name = unsafe { CStr::from_ptr(record.pw_name) }
            .to_bytes()
            .to_vec();
        (0, Some((record.pw_gid, name)))
    })
}

fn group_members_are_only(gid: u32, name: &[u8]) -> bool {
    with_buffer(|buffer| {
        let mut record = std::mem::MaybeUninit::<libc::group>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: getgrgid_r writes into the supplied record and buffer.
        let status = unsafe {
            libc::getgrgid_r(
                gid,
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status != 0 || result.is_null() {
            return (status, None);
        }
        // SAFETY: a successful lookup initialized the record; its member list
        // is a null-terminated array of strings in `buffer`.
        let record = unsafe { record.assume_init() };
        let mut member = record.gr_mem;
        while !member.is_null() && !unsafe { *member }.is_null() {
            if unsafe { CStr::from_ptr(*member) }.to_bytes() != name {
                return (0, Some(false));
            }
            member = unsafe { member.add(1) };
        }
        (0, Some(true))
    })
    .unwrap_or(false)
}

/// The account database is walked through one process-wide cursor.
static ACCOUNT_WALK: Mutex<()> = Mutex::new(());

fn no_other_account_has_primary(gid: u32, uid: u32) -> bool {
    let _walk = ACCOUNT_WALK.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: the cursor is used only while `ACCOUNT_WALK` is held.
    unsafe { libc::setpwent() };
    let mut size = 16 * 1024;
    let mut buffer = vec![0u8; size];
    let alone = loop {
        let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: getpwent_r writes into the supplied record and buffer.
        let status = unsafe {
            libc::getpwent_r(
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && size < 1 << 20 {
            size *= 2;
            buffer = vec![0u8; size];
            continue;
        }
        if status == libc::ENOENT || (status == 0 && result.is_null()) {
            break true;
        }
        if status != 0 {
            break false;
        }
        // SAFETY: a successful entry initialized the record.
        let record = unsafe { record.assume_init() };
        if record.pw_gid == gid && record.pw_uid != uid {
            break false;
        }
    };
    // SAFETY: closes the cursor opened above, still under `ACCOUNT_WALK`.
    unsafe { libc::endpwent() };
    alone
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 1000;

    #[test]
    fn a_storage_base_may_be_written_only_by_the_account() {
        let mut asked = false;
        assert_eq!(
            permission_problem(ME, 0o40755, ME, || {
                asked = true;
                false
            }),
            None
        );
        assert!(
            !asked,
            "a base its group cannot write needs no group lookup"
        );
        // Ubuntu's and Mint's umask 002 leaves a folder the account's private group can write.
        assert_eq!(permission_problem(ME, 0o40775, ME, || true), None);
        let shared = permission_problem(ME, 0o40775, ME, || false).expect("a shared group");
        assert_eq!(shared, BasePermissionProblem::OthersCanWrite);
        let shared = shared.to_string();
        assert!(shared.contains("chmod g-w") && shared.contains("chmod +t"));
        assert!(shared.contains("Settings, Worktree storage"));
        assert_eq!(permission_problem(ME, 0o41775, ME, || false), None);
        assert!(permission_problem(ME, 0o40777, ME, || true).is_some());
        assert!(permission_problem(ME, 0o41777, ME, || true).is_some());
        assert_eq!(permission_problem(0, 0o40755, ME, || false), None);
        assert!(permission_problem(0, 0o40775, ME, || true).is_some());
        assert!(permission_problem(1001, 0o40755, ME, || true).is_some());
    }

    fn acl(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut bytes = ACL_VERSION.to_le_bytes().to_vec();
        for (tag, permissions, id) in entries {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(permissions.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        bytes
    }

    const UNNAMED: u32 = u32::MAX;

    /// The owner, owning group, mask and others entries every list holds
    /// around its named ones: `rwxrwxr-x`.
    fn acl_naming(named: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut entries = vec![(0x01, 7, UNNAMED), (0x04, 7, UNNAMED)];
        entries.extend(named);
        entries.extend([(0x10, 7, UNNAMED), (0x20, 5, UNNAMED)]);
        acl(&entries)
    }

    #[test]
    fn an_access_control_list_shares_a_folder_when_it_names_another_writer() {
        assert!(!acl_grants_named_write(&acl_naming(&[]), ME, ME));
        // What `setfacl -m u:1001:rwx` and `setfacl -m g:1001:rwx` store.
        assert!(acl_grants_named_write(
            &acl_naming(&[(ACL_USER, 7, 1001)]),
            ME,
            ME
        ));
        assert!(acl_grants_named_write(
            &acl_naming(&[(ACL_GROUP, 7, 1001)]),
            ME,
            ME
        ));
        assert!(!acl_grants_named_write(
            &acl_naming(&[(ACL_USER, 5, 1001), (ACL_GROUP, 5, 1001)]),
            ME,
            ME
        ));
        assert!(!acl_grants_named_write(
            &acl_naming(&[(ACL_USER, 7, ME), (ACL_GROUP, 7, 2000)]),
            2000,
            ME
        ));
        // The same bytes written out, so the encoding itself is fixed.
        let user: [u8; 12] = [2, 0, 0, 0, 2, 0, 2, 0, 0xe9, 3, 0, 0];
        assert!(acl_grants_named_write(&user, ME, ME));
        let group: [u8; 12] = [2, 0, 0, 0, 8, 0, 2, 0, 0xe9, 3, 0, 0];
        assert!(acl_grants_named_write(&group, ME, ME));
    }

    #[test]
    fn an_access_control_list_that_cannot_be_understood_counts_as_shared() {
        assert!(acl_grants_named_write(&[], ME, ME));
        assert!(acl_grants_named_write(&[2, 0, 0], ME, ME));
        assert!(acl_grants_named_write(&[3, 0, 0, 0], ME, ME));
        assert!(acl_grants_named_write(&[2, 0, 0, 0, 2, 0, 5, 0], ME, ME));
        assert!(access_acl_grants_named_write(
            Path::new("/nonexistent/storage-base"),
            ME,
            ME
        ));
    }

    #[test]
    fn a_group_that_is_not_the_accounts_primary_group_is_never_private() {
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        assert!(!group_is_private_to_account(gid.wrapping_add(1), uid));
    }
}
