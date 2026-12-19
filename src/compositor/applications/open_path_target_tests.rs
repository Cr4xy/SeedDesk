use super::*;
use std::os::unix::fs::symlink;

/// A session home the walk never meets, so only the reserved system places
/// are forbidden.
const HOME: &str = "/nonexistent-session-home";

fn walk(path: &Path, confirmed: Option<&Path>) -> Result<OpenPathTarget> {
    walk_open_path(
        path.as_os_str().as_bytes(),
        Path::new(HOME),
        confirmed,
        &ProtectedPlaces::default(),
        &[],
    )
}

fn question(error: &anyhow::Error) -> Option<&OpenPathQuestion> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<OpenPathQuestion>())
}

fn account_folder() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let real = fs::canonicalize(temp.path()).unwrap();
    let chosen = real.join("chosen.txt");
    let other = real.join("other.txt");
    seeddesk_atomic_file::write(&chosen, b"chosen").unwrap();
    seeddesk_atomic_file::write(&other, b"other").unwrap();
    (temp, chosen, other)
}

#[test]
fn a_plain_file_and_folder_walk_to_themselves_with_their_write_access() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    let read_only = folder.join("read-only.txt");
    seeddesk_atomic_file::write(&read_only, b"kept").unwrap();
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o444)).unwrap();

    let file = walk(&chosen, None).unwrap();
    assert_eq!(file.walked, chosen);
    assert_eq!(file.requested, chosen);
    assert!(file.writable);
    let metadata = fs::metadata(&chosen).unwrap();
    assert_eq!((file.device, file.inode), (metadata.dev(), metadata.ino()));

    let directory = walk(&folder, None).unwrap();
    assert_eq!(directory.walked, folder);
    assert!(directory.writable);

    let kept = walk(&read_only, None).unwrap();
    assert!(!kept.writable, "a read-only file was bound writable");
    drop(temp);
}

#[test]
fn a_confirmed_target_is_opened_and_any_other_is_asked_about_again() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, other) = account_folder();
    let link = chosen.parent().unwrap().join("link.txt");
    symlink(&other, &link).unwrap();
    let opened = walk(&link, Some(&other)).unwrap();
    assert_eq!(opened.requested, link);
    assert_eq!(opened.walked, other);

    // The link now leads elsewhere than the person was shown.
    fs::remove_file(&link).unwrap();
    symlink(&chosen, &link).unwrap();
    let error = walk(&link, Some(&other)).expect_err("another place than the one confirmed");
    let asked = question(&error).expect("open-path question");
    assert_eq!(
        asked.link.as_ref().map(|refused| &refused.target),
        Some(&chosen)
    );
    assert!(asked.own_files.is_none());
    drop(temp);
}

#[test]
fn parent_traversal_and_malformed_paths_stay_refused() {
    seeddesk_test_seal::seal_test!();
    for raw in [
        &b""[..],
        b"relative/path",
        b"/tmp/../etc/passwd",
        b"/home/with\0nul",
    ] {
        let error = walk_open_path(raw, Path::new(HOME), None, &ProtectedPlaces::default(), &[])
            .expect_err("malformed");
        assert!(question(&error).is_none(), "{error:#}");
    }
    let error = walk(Path::new("/usr"), None).expect_err("a reserved system place");
    assert!(
        format!("{error:#}").contains("protected host path"),
        "{error:#}"
    );
}

#[test]
fn an_object_another_bind_already_shows_is_refused() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, other) = account_folder();
    let target = walk(&chosen, None).unwrap();
    refuse_object_bound_elsewhere(&[other], &target).unwrap();
    let error = refuse_object_bound_elsewhere(&[chosen], &target)
        .expect_err("the object is another bind's source");
    assert!(
        format!("{error:#}").contains("already part of the app's sandbox"),
        "{error:#}"
    );
    drop(temp);
}

#[test]
fn the_check_reads_exactly_one_object_one_path_and_a_program() {
    seeddesk_test_seal::seal_test!();
    let arguments = |parts: &[&str]| parts.iter().map(OsString::from).collect::<Vec<_>>();
    let parsed = parse_app_open_path_check_args(&arguments(&[
        "--expect",
        "2049:77",
        "/home/someone/chosen.txt",
        "--",
        "/usr/bin/true",
        "--flag",
    ]))
    .unwrap();
    assert_eq!(
        parsed,
        AppOpenPathCheckArgs {
            device: 2049,
            inode: 77,
            path: PathBuf::from("/home/someone/chosen.txt"),
            program: OsString::from("/usr/bin/true"),
            args: vec![OsString::from("--flag")],
        }
    );
    for invalid in [
        &[][..],
        &["--expect", "2049:77", "/home/someone/chosen.txt", "--"],
        &["--expect", "2049:77", "/home/someone/chosen.txt", "--", ""],
        &[
            "--expect",
            "2049",
            "/home/someone/chosen.txt",
            "--",
            "/usr/bin/true",
        ],
        &[
            "--expect",
            "x:77",
            "/home/someone/chosen.txt",
            "--",
            "/usr/bin/true",
        ],
        &["--expect", "2049:77", "relative.txt", "--", "/usr/bin/true"],
        &[
            "--expected",
            "2049:77",
            "/home/someone/chosen.txt",
            "--",
            "/usr/bin/true",
        ],
        &[
            "--expect",
            "2049:77",
            "/home/someone/chosen.txt",
            "/usr/bin/true",
            "x",
        ],
    ] {
        assert!(
            parse_app_open_path_check_args(&arguments(invalid)).is_err(),
            "{invalid:?}"
        );
    }
}

#[test]
fn outside_a_mount_the_check_finds_no_mounted_object() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let metadata = fs::metadata(&chosen).unwrap();
    assert!(!mounted_object_matches(&chosen, metadata.dev(), metadata.ino()).unwrap());
    drop(temp);
}

#[test]
fn protected_places_and_kept_answers_govern_open_path_questions() {
    seeddesk_test_seal::seal_test!();
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let home = root.join("home");
    let store = home.join(".local/share/seeddesk");
    let store_file = store.join("state.json");
    let checkout = root.join("projects/SeedDesk");
    let checkout_file = checkout.join("src/main.rs");
    let read_only = checkout.join("README.md");
    let sibling = root.join("projects/SeedDesk-notes");
    let sibling_file = sibling.join("todo.txt");
    let free_file = home.join("Documents/plain.txt");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(checkout.join("src")).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    fs::create_dir_all(free_file.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&store_file, b"{}").unwrap();
    seeddesk_atomic_file::write(&checkout_file, b"fn main() {}").unwrap();
    seeddesk_atomic_file::write(&read_only, b"readme").unwrap();
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o444)).unwrap();
    seeddesk_atomic_file::write(&sibling_file, b"notes").unwrap();
    seeddesk_atomic_file::write(&free_file, b"plain").unwrap();

    let (places, errors) = ProtectedPlaces::new(&home, &[], Some(&checkout));
    assert!(errors.is_empty(), "{errors:?}");
    let check = |path: &Path, confirmed: Option<&Path>, kept: &[KeptOpenPath]| {
        walk_open_path(path.as_os_str().as_bytes(), &home, confirmed, &places, kept)
    };

    // Free file passes with no question.
    assert_eq!(check(&free_file, None, &[]).unwrap().walked, free_file);

    // `projects` holds SeedDesk's checkout -> HoldsStore; session home itself
    // remains refused by `is_forbidden_open_path`.
    let projects = root.join("projects");
    let err = check(&projects, None, &[]).expect_err("projects holds checkout");
    let asked = question(&err).expect("open-path question");
    assert!(asked.link.is_none());
    assert!(matches!(asked.own_files, Some(Standing::HoldsStore(_))));
    assert_eq!(asked.target, projects);
    assert!(asked.write);

    // `home/.local` holds SeedDesk's session home store -> HoldsStore.
    let dot_local = home.join(".local");
    let err = check(&dot_local, None, &[]).expect_err(".local holds store");
    let asked = question(&err).expect("open-path question");
    assert!(asked.link.is_none());
    assert!(matches!(asked.own_files, Some(Standing::HoldsStore(_))));
    assert_eq!(asked.target, dot_local);

    // File inside session home store -> Store.
    let err = check(&store_file, None, &[]).expect_err("store file");
    let asked = question(&err).expect("open-path question");
    assert!(asked.link.is_none());
    assert!(matches!(asked.own_files, Some(Standing::Store(_))));
    assert_eq!(asked.target, store_file);

    // Checkout file -> Checkout, and confirmation lets it through preserving writable.
    let err = check(&checkout_file, None, &[]).expect_err("checkout file");
    let asked = question(&err).expect("open-path question");
    assert_eq!(asked.own_files, Some(Standing::Checkout));
    assert!(asked.write);
    let confirmed = check(&checkout_file, Some(&checkout_file), &[]).unwrap();
    assert!(confirmed.writable);

    // Read-only file inside checkout reports write == false.
    let err = check(&read_only, None, &[]).expect_err("read-only checkout file");
    let asked = question(&err).expect("open-path question");
    assert_eq!(asked.own_files, Some(Standing::Checkout));
    assert!(!asked.write);
    let confirmed_ro = check(&read_only, Some(&read_only), &[]).unwrap();
    assert!(!confirmed_ro.writable);

    // Kept read-only answer covers read-only file, not writable file.
    let kept_read = [KeptOpenPath {
        place: checkout.as_os_str().as_bytes().to_vec(),
        write: false,
    }];
    assert!(check(&read_only, None, &kept_read).is_ok());
    assert!(
        question(&check(&checkout_file, None, &kept_read).unwrap_err())
            .and_then(|q| q.own_files.as_ref())
            .is_some()
    );

    // Kept write answer covers both writable and read-only files inside checkout,
    // does not cover parent folder or sibling prefix.
    let kept_write = [KeptOpenPath {
        place: checkout.as_os_str().as_bytes().to_vec(),
        write: true,
    }];
    assert!(check(&checkout_file, None, &kept_write).is_ok());
    assert!(check(&read_only, None, &kept_write).is_ok());
    assert!(check(&sibling_file, None, &kept_write).is_ok());
    let kept_store_only = [KeptOpenPath {
        place: store.as_os_str().as_bytes().to_vec(),
        write: true,
    }];
    assert!(
        question(&check(&dot_local, None, &kept_store_only).unwrap_err())
            .and_then(|q| q.own_files.as_ref())
            .is_some()
    );

    // Combined link + Store produces one OpenPathQuestion naming both.
    let link = home.join("Documents/jump-to-store");
    symlink(&store_file, &link).unwrap();
    let err = check(&link, None, &[]).expect_err("link to store");
    let asked = question(&err).expect("combined question");
    assert!(asked.link.is_some());
    assert!(matches!(asked.own_files, Some(Standing::Store(_))));
    assert_eq!(asked.target, store_file);

    // Even when the store is kept, a symlink leading there still asks about the link alone.
    let err = check(&link, None, &kept_store_only).expect_err("link to kept store");
    let asked = question(&err).expect("link-only question");
    assert!(asked.link.is_some());
    assert!(asked.own_files.is_none());

    // Confirming the target passes the combined link + Store launch.
    assert_eq!(
        check(&link, Some(&store_file), &[]).unwrap().walked,
        store_file
    );
}

#[test]
fn socket_open_path_is_refused_without_a_question() {
    seeddesk_test_seal::seal_test!();
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let socket = root.join("daemon.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let error = walk(&socket, None).expect_err("socket must be refused");
    assert!(question(&error).is_none(), "{error:#}");
    assert!(
        format!("{error:#}").contains("neither a file nor a folder"),
        "{error:#}"
    );
}
