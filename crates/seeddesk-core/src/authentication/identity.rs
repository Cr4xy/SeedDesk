//! Bounded NSS identity lookup; no direct passwd/shadow-file interpretation.
use anyhow::{bail, Context, Result};
use std::{ffi::CStr, path::PathBuf};

pub struct Account {
    pub user: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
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
        let home = unsafe { CStr::from_ptr(record.pw_dir) }
            .to_str()
            .context("NSS home is not UTF-8")?;
        return Ok(Account {
            user,
            uid: record.pw_uid,
            gid: record.pw_gid,
            home: PathBuf::from(home),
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

/// The console login unit instance an account starts and stops, for an NSS
/// name [`supported_name`] accepts. It matches systemd's string escaping,
/// including an initial dot, so `%I` recovers the exact NSS name.
pub fn console_login_unit(user: &str) -> Option<String> {
    if !supported_name(user) {
        return None;
    }
    let mut unit = String::from("seeddesk-login@");
    for (index, byte) in user.bytes().enumerate() {
        if byte.is_ascii_alphanumeric() || byte == b'_' || (byte == b'.' && index != 0) {
            unit.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(unit, "\\x{byte:02x}");
        }
    }
    unit.push_str(".service");
    // systemd refuses a unit name longer than this.
    (unit.len() <= 255).then_some(unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_login_units_preserve_nss_names_through_systemd_escaping() {
        for (user, expected) in [
            ("seedtest", "seeddesk-login@seedtest.service"),
            ("a-b@domain", "seeddesk-login@a\\x2db\\x40domain.service"),
            (".user", "seeddesk-login@\\x2euser.service"),
            ("A_b.c", "seeddesk-login@A_b.c.service"),
        ] {
            assert_eq!(console_login_unit(user).as_deref(), Some(expected));
        }
        assert_eq!(console_login_unit("user/name"), None);
        assert_eq!(console_login_unit(""), None);
        // Every byte escaped takes four, so a long enough supported name no
        // longer fits a unit name.
        assert_eq!(console_login_unit(&"-".repeat(64)), None);
    }
}
