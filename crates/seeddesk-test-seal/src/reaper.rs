//! The namespace reaper needs capabilities only while setting up the seal.

use std::io;

/// Give the reaper the credentials the test will have after exec, before
/// forking it, so process observation cannot race the capability change.
pub(super) unsafe fn drop_capabilities() -> io::Result<()> {
    // linux/capability.h, version 3: two sets of 32 capability bits.
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::pid_t,
    }
    #[derive(Clone, Copy)]
    #[repr(C)]
    struct Capabilities {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let header = Header {
        version: 0x2008_0522,
        pid: 0,
    };
    let capabilities = [Capabilities {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    }; 2];
    // Clearing permitted and inheritable also clears ambient capabilities.
    // Lowering capabilities leaves dumpability and the parent-death signal
    // unchanged. The bounding set is unchanged, as for the ordinary test exec.
    unsafe {
        super::check(libc::syscall(
            libc::SYS_capset,
            &header as *const Header,
            capabilities.as_ptr(),
        ) as libc::c_int)
    }
}

#[cfg(test)]
mod tests {
    use crate::{is_sealed, run_sealed, SESSION_VARIABLES};
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn reaper_process_facts_are_readable_in_direct_and_nested_seals() {
        const NAME: &str =
            "reaper::tests::reaper_process_facts_are_readable_in_direct_and_nested_seals";
        const DEPTH: &str = "SEAL_REAPER_DEPTH";
        if !is_sealed() {
            run_sealed(NAME, &[(DEPTH, "0".into())]);
            return;
        }
        let reaper = fs::metadata("/proc/1/exe")
            .expect("the test must be able to observe its reaper's executable");
        let own = fs::metadata("/proc/self/exe").unwrap();
        assert_eq!((reaper.dev(), reaper.ino()), (own.dev(), own.ino()));
        assert!(!fs::read_link("/proc/1/exe").unwrap().as_os_str().is_empty());
        assert!(!fs::read("/proc/1/cmdline").unwrap().is_empty());
        let environment = fs::read("/proc/1/environ")
            .expect("the test must be able to observe its reaper's session fields");
        for variable in SESSION_VARIABLES {
            let prefix = format!("{variable}=");
            assert!(
                !environment
                    .split(|byte| *byte == 0)
                    .any(|entry| entry.starts_with(prefix.as_bytes())),
                "the reaper inherited a host session field: {variable}"
            );
        }
        let status = fs::read_to_string("/proc/1/status").unwrap();
        for field in ["CapInh:", "CapPrm:", "CapEff:", "CapAmb:"] {
            let value = status
                .lines()
                .find_map(|line| line.strip_prefix(field))
                .expect("the reaper's capability status");
            assert_eq!(u64::from_str_radix(value.trim(), 16).unwrap(), 0, "{field}");
        }
        if std::env::var(DEPTH).unwrap() == "0" {
            run_sealed(NAME, &[(DEPTH, "1".into())]);
        }
    }
}
