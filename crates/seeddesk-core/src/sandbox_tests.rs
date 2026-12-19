use super::*;
use std::{ffi::OsStr, os::unix::fs::PermissionsExt};

fn entry(directory: &Path, mode: u32) -> PathBuf {
    let path = directory.join("namespace-exec");
    seeddesk_atomic_file::write(&path, b"#!/bin/sh\nexec \"$@\"\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    path
}

fn names(command: &std::process::Command) -> Vec<&OsStr> {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .collect()
}

#[test]
fn an_entry_this_account_may_run_wraps_the_program() {
    let scratch = tempfile::tempdir().unwrap();
    for mode in [0o700, 0o755] {
        let entry = entry(scratch.path(), mode);
        assert_eq!(namespace_entry(&entry), Some(entry.as_path()), "{mode:o}");
        let command = namespace_command_at(&entry, "/usr/bin/bwrap");
        assert_eq!(
            names(&command),
            [entry.as_os_str(), OsStr::new("/usr/bin/bwrap")]
        );
        let background =
            background_namespace_command_at(&entry, Path::new("/usr/bin/bwrap")).unwrap();
        let background = names(&background);
        let wrapper = background
            .iter()
            .position(|name| *name == entry.as_os_str())
            .expect("the background command runs the entry");
        assert_eq!(background[wrapper + 1], OsStr::new("/usr/bin/bwrap"));
    }
}

#[test]
fn an_entry_this_account_may_not_run_leaves_the_program_as_on_a_host_without_one() {
    // The host package grants only its desktop account execute access; for
    // every other account the installed entry is like this one.
    let scratch = tempfile::tempdir().unwrap();
    let unexecutable = entry(scratch.path(), 0o644);
    let missing = scratch.path().join("absent");
    for entry in [unexecutable.as_path(), missing.as_path(), scratch.path()] {
        assert_eq!(namespace_entry(entry), None, "{}", entry.display());
        let command = namespace_command_at(entry, "/usr/bin/bwrap");
        assert_eq!(names(&command), [OsStr::new("/usr/bin/bwrap")]);
        let background =
            background_namespace_command_at(entry, Path::new("/usr/bin/bwrap")).unwrap();
        let background = names(&background);
        assert!(!background.contains(&entry.as_os_str()), "{background:?}");
        assert!(background.contains(&OsStr::new("/usr/bin/bwrap")));
    }
}
