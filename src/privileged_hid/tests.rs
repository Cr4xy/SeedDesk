use super::*;
use std::os::fd::AsRawFd;

#[test]
fn pin_refuses_regular_files_without_opening_a_driver() {
    let scratch = std::env::temp_dir().join(format!("seeddesk-hid-pin-{}", std::process::id()));
    seeddesk_atomic_file::write(&scratch, b"fixture").unwrap();
    assert!(pin(&scratch).is_err());
    fs::remove_file(&scratch).unwrap();
    let node = pin(Path::new("/dev/null")).unwrap();
    let flags = unsafe { libc::fcntl(node.as_raw_fd(), libc::F_GETFL) };
    assert_ne!(flags & libc::O_PATH, 0);
}
