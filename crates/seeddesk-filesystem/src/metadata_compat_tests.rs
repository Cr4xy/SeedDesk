use super::*;
#[test]
fn native_reader_keeps_raw_legacy_paths_dates_and_first_keys() {
    let bytes=b"[Trash Info]\r\nPath=/home/me//folder/./raw-%FF\r\nPath=/ignored\nDeletionDate=old-\xFE\nDeletionDate=ignored\n";
    assert!(parse(bytes).is_err());
    let info = parse_native(bytes).unwrap();
    assert_eq!(
        info.path.as_os_str().as_bytes(),
        b"/home/me//folder/./raw-\xFF"
    );
    assert_eq!(info.deletion_date, b"old-\xFE");
    assert_eq!(
        original_native(
            &info,
            Path::new("/home/me/.local/share"),
            true,
            Path::new("/home/me/.local/share/Trash")
        )
        .unwrap(),
        info.path
    );
}
#[test]
fn native_and_checked_metadata_never_accept_escape_or_traversal() {
    for bytes in [b"../file".as_slice(), b"a/../file", b"%00", b"%GG", b"%A"] {
        assert!(decode_path(bytes).is_err());
        assert!(decode_native_path(bytes).is_err());
    }
}
