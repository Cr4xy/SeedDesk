//! Bounded NSS identity lookup; no direct passwd/shadow-file interpretation.
use anyhow::{bail, Context, Result};
use std::ffi::CStr;

pub struct Account {
    pub user: String,
    pub uid: u32,
    pub gid: u32,
}

pub fn by_uid(uid: u32) -> Result<Account> {
    let mut size = 4096;
    loop {
        let mut buffer = vec![0u8; size];
        let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: getpwuid_r writes into the supplied record and bounded buffer.
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                size,
                &mut result,
            )
        };
        if status == libc::ERANGE && size < 1_048_576 {
            size *= 2;
            continue;
        }
        if status != 0 || result.is_null() {
            bail!("The session account could not be resolved through NSS");
        }
        // SAFETY: successful lookup initialized record; strings live in buffer.
        let record = unsafe { record.assume_init() };
        if record.pw_uid != uid || record.pw_name.is_null() || record.pw_dir.is_null() {
            bail!("NSS returned an incomplete account");
        }
        let user = unsafe { CStr::from_ptr(record.pw_name) }
            .to_str()
            .context("NSS account name is not UTF-8")?
            .to_owned();
        // The account side requires a UTF-8 home; refuse any other here too.
        unsafe { CStr::from_ptr(record.pw_dir) }
            .to_str()
            .context("NSS home is not UTF-8")?;
        return Ok(Account {
            user,
            uid: record.pw_uid,
            gid: record.pw_gid,
        });
    }
}

/// These names can be embedded in the managed unit's existing environment
/// syntax without shell or systemd expansion. Other NSS naming schemes remain
/// explicitly unsupported at session startup.
pub fn supported_name(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 256
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'))
}
