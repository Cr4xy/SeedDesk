use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn owned_unreadable_files_change_without_opening_their_contents() {
    let scratch = crate::test_support::Directory::new("permissions-unreadable");
    scratch.write("file", b"unchanged");
    let path = scratch.join("file");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
    let selected = Selection::inspect(&path).unwrap();
    assert!(selected.details().editable);
    assert_eq!(selected.details().mode, 0);
    let updated = selected.apply(0o640).unwrap();
    assert_eq!(updated.details().mode, 0o640);
    assert_eq!(fs::read(path).unwrap(), b"unchanged");
    assert!(selected.apply(0o600).is_err());
}

#[test]
fn replacement_and_symlinks_never_receive_old_permission_authority() {
    let scratch = crate::test_support::Directory::new("permissions-identity");
    scratch.write("file", b"original");
    let path = scratch.join("file");
    let selected = Selection::inspect(&path).unwrap();
    fs::rename(&path, scratch.join("old")).unwrap();
    scratch.write("file", b"replacement");
    let replacement_mode = fs::metadata(&path).unwrap().mode();
    assert!(selected.apply(0o777).is_err());
    assert_eq!(fs::metadata(&path).unwrap().mode(), replacement_mode);
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(scratch.join("old"), &path).unwrap();
    let link = Selection::inspect(&path).unwrap();
    assert!(!link.details().editable);
    assert!(link.apply(0o777).is_err());
    assert!(selected.apply(0o777).is_err());
}

#[test]
fn directories_change_only_the_selected_object_and_keep_special_bits() {
    let scratch = crate::test_support::Directory::new("permissions-directory");
    scratch.write("folder/child", b"child");
    let path = scratch.join("folder");
    let child_mode = fs::metadata(path.join("child")).unwrap().mode();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o1700)).unwrap();
    let selected = Selection::inspect(&path).unwrap();
    assert!(selected.details().directory);
    assert!(selected.apply(0o4755).is_err());
    let updated = selected.apply(0o750).unwrap();
    assert_eq!(updated.details().mode, 0o1750);
    assert_eq!(fs::metadata(path.join("child")).unwrap().mode(), child_mode);
}

#[test]
fn ownership_and_another_permission_edit_are_rechecked() {
    let scratch = crate::test_support::Directory::new("permissions-stale");
    scratch.write("file", b"original");
    let path = scratch.join("file");
    let selected = Selection::inspect(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(selected.apply(0o600).is_err());
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o700);
    let mut selection = Selection::inspect(&path).unwrap();
    selection.details.owner = selection.details.owner.wrapping_add(1);
    selection.observed.owner = selection.observed.owner.wrapping_add(1);
    assert!(selection.apply(0o600).is_err());
    assert_eq!(fs::metadata(path).unwrap().mode() & 0o7777, 0o700);
}
