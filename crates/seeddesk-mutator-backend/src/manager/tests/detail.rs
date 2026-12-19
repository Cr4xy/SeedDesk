use super::*;

#[test]
fn manager_log_reader_rejects_special_files_and_bounds_allocation_amplification() {
    let directory = tempfile::tempdir().unwrap();
    let fifo = directory.path().join("fifo");
    let fifo_name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    assert!(read_manager_log(&fifo).is_err());

    let target = directory.path().join("target");
    seeddesk_atomic_file::write(&target, b"line\n").unwrap();
    let link = directory.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(read_manager_log(&link).is_err());

    let flood = directory.path().join("flood");
    seeddesk_atomic_file::write(&flood, "\n".repeat(MANAGER_DETAIL_LINE_LIMIT * 4)).unwrap();
    let lines = read_manager_log(&flood).unwrap();
    assert!(lines.len() <= MANAGER_DETAIL_LINE_LIMIT + 1);

    let long = directory.path().join("long");
    seeddesk_atomic_file::write(&long, "x".repeat(MANAGER_DETAIL_LINE_BYTES * 4)).unwrap();
    let lines = read_manager_log(&long).unwrap();
    assert!(lines
        .iter()
        .all(|line| line.len() <= MANAGER_DETAIL_LINE_BYTES));
}
