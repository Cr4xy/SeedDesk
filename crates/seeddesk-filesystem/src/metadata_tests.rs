use super::*;

#[test]
fn metadata_round_trips_raw_names_and_delimiters() {
    let path = PathBuf::from(OsString::from_vec(b"/home/name\xff\n%= ".to_vec()));
    let bytes = serialize(&path, "2026-10-14T23:00:00").unwrap();
    assert!(bytes.windows(12).any(|part| part == b"%FF%0A%25%3D"));
    let info = parse(&bytes).unwrap();
    assert_eq!(info.path, path);
    assert_eq!(info.deletion_date, b"2026-10-14T23:00:00");
}

#[test]
fn native_first_key_and_extension_behavior_is_preserved() {
    let info = parse(b"[Trash Info]\r\nUnknown=value\r\nPath=first%FF\r\nPath=second\r\nDeletionDate=older-date\r\nDeletionDate=later\r\n").unwrap();
    assert_eq!(info.path.as_os_str().as_bytes(), b"first\xff");
    assert_eq!(info.deletion_date, b"older-date");
    assert_eq!(
        original(
            &info,
            Path::new("/volume"),
            false,
            Path::new("/volume/.Trash-1")
        )
        .unwrap(),
        PathBuf::from(OsString::from_vec(b"/volume/first\xff".to_vec()))
    );
}

#[test]
fn malformed_metadata_cannot_escape_a_volume() {
    for raw in [
        b"%".as_slice(),
        b"%00",
        b"%XX",
        b"../escape",
        b"a/../b",
        b"a/./b",
        b"a//b",
        b"/",
    ] {
        assert!(decode_path(raw).is_err(), "{raw:?}");
    }
    let info = parse(b"[Trash Info]\nPath=/absolute\nDeletionDate=old\n").unwrap();
    assert!(original(
        &info,
        Path::new("/volume"),
        false,
        Path::new("/volume/.Trash-1")
    )
    .is_err());
    let info = parse(b"[Trash Info]\nPath=.Trash-1/files/item\nDeletionDate=old\n").unwrap();
    assert!(original(
        &info,
        Path::new("/volume"),
        false,
        Path::new("/volume/.Trash-1")
    )
    .is_err());
    assert!(matches!(
        parse(&vec![b'a'; MAX_INFO + 1]),
        Err(MetadataError::TooLarge)
    ));
}

#[test]
fn new_dates_are_explicit_and_calendar_checked() {
    for date in [
        "2024-02-29T23:59:59",
        "2000-02-29T00:00:00",
        "2026-10-14T23:00:00",
    ] {
        validate_deletion_date(date).unwrap();
    }
    for date in [
        "1900-02-29T00:00:00",
        "2026-02-29T00:00:00",
        "2026-10-14T24:00:00",
        "2026-10-14T23:60:00",
        "2026-10-14T23:00:60",
        "0000-10-14T23:00:00",
        "2026-10-14T23:00:00Z",
        "2026-00-14T23:00:00",
        "now\nPath=evil",
    ] {
        assert!(validate_deletion_date(date).is_err(), "{date}");
    }
}
