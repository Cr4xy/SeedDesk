//! Permanent credentials for session-user helpers.
use super::identity::Account;
use anyhow::{bail, Result};

/// Called after exec by an account helper.
/// No policy, module or response is read until this succeeds. This process
/// never launches desktop applications or returns to privileged work.
pub(crate) fn enter(account: &Account) -> Result<()> {
    if account.uid == 0 || account.gid == 0 {
        bail!("A session helper requires a non-root session account and primary group");
    }
    let parent = unsafe { libc::getppid() };
    if unsafe { libc::geteuid() } != account.uid {
        bail!("A session helper must already run as the session account");
    }
    // Protect immediately, before checking all IDs or clearing capabilities.
    super::protect_process_credentials()?;
    let mut uids = [0; 3];
    let mut gids = [0; 3];
    let [real, effective, saved] = &mut uids;
    check(unsafe { libc::getresuid(real, effective, saved) })?;
    let [real, effective, saved] = &mut gids;
    check(unsafe { libc::getresgid(real, effective, saved) })?;
    if !ordinary_ids(account, uids, gids) {
        bail!("The session helper's credentials do not match the session account");
    }
    // Clear cap v3 bits only; keep bounding set and do NOT set no_new_privs/seccomp because
    // unix_chkpwd needs setuid/setgid.
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::pid_t,
    }
    let header = Header {
        version: 0x2008_0522,
        pid: 0,
    };
    let bits = [0u32; 6];
    check(unsafe { libc::syscall(libc::SYS_capset, &header, bits.as_ptr()) as i32 })?;
    // Dumpability was protected before reading any policy or response.
    // Set PDEATHSIG and close the parent-death race.
    check(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) })?;
    if parent <= 1 || unsafe { libc::getppid() } != parent {
        bail!("The session helper's parent ended during credential setup");
    }
    super::forbid_core_dumps()?;
    Ok(())
}

fn check(status: i32) -> std::io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn ordinary_ids(account: &Account, uids: [u32; 3], gids: [u32; 3]) -> bool {
    account.uid != 0 && account.gid != 0 && uids == [account.uid; 3] && gids == [account.gid; 3]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_saved_root_or_foreign_identity_can_reach_pam() {
        let account = Account {
            user: "fixture".into(),
            uid: 1001,
            gid: 1002,
            home: "/home/fixture".into(),
        };
        assert!(ordinary_ids(&account, [1001; 3], [1002; 3]));
        for slot in 0..3 {
            for foreign in [0, 1003] {
                let mut uids = [1001; 3];
                uids[slot] = foreign;
                assert!(!ordinary_ids(&account, uids, [1002; 3]));
                let mut gids = [1002; 3];
                gids[slot] = foreign;
                assert!(!ordinary_ids(&account, [1001; 3], gids));
            }
        }
    }
}
