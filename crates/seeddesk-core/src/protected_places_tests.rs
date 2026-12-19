use super::*;
use std::{fs, os::unix::fs::symlink};

fn walk(path: &Path) -> LinkWalk {
    link_free::walk_links(path).unwrap_or_else(|error| panic!("walk {}: {error:#}", path.display()))
}

struct SessionFixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    projects: PathBuf,
    checkout: PathBuf,
    dot_git: PathBuf,
    worktrees: PathBuf,
    runtime: PathBuf,
}

impl SessionFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let projects = root.join("projects");
        let checkout = projects.join("SeedDesk");
        let dot_git = checkout.join(".git");
        let worktrees = projects.join(MUTATOR_WORKTREE_STORAGE_ROOT_NAME);
        let runtime = root.join("runtime");

        fs::create_dir_all(dot_git.join("seeddesk")).unwrap();
        seeddesk_atomic_file::write(dot_git.join("seeddesk/x"), b"state").unwrap();
        fs::create_dir_all(checkout.join("src")).unwrap();
        seeddesk_atomic_file::write(checkout.join("src/main.rs"), b"fn main() {}").unwrap();
        fs::create_dir_all(&worktrees).unwrap();
        fs::create_dir_all(projects.join("other")).unwrap();
        seeddesk_atomic_file::write(projects.join("other/readme.txt"), b"ok").unwrap();

        fs::create_dir_all(home.join(".config/seeddesk")).unwrap();
        fs::create_dir_all(home.join(".local/share/seeddesk/app-data/a")).unwrap();
        fs::create_dir_all(home.join(".cache")).unwrap();
        fs::create_dir_all(home.join("Documents")).unwrap();
        seeddesk_atomic_file::write(home.join("Documents/note.txt"), b"hi").unwrap();

        fs::create_dir_all(runtime.join("pulse")).unwrap();
        // Quarantine folder is intentionally omitted.

        Self {
            _temp: temp,
            root,
            home,
            projects,
            checkout,
            dot_git,
            worktrees,
            runtime,
        }
    }

    fn places(&self) -> (ProtectedPlaces, Vec<anyhow::Error>) {
        ProtectedPlaces::new(
            &self.home,
            std::slice::from_ref(&self.runtime),
            Some(&self.checkout),
        )
    }
}

#[test]
fn fixed_stores_checkout_ancestors_and_free_places_are_classified() {
    seeddesk_test_seal::seal_test!();
    let fixture = SessionFixture::new();
    let (places, errors) = fixture.places();
    assert!(errors.is_empty(), "{errors:?}");

    for store in [
        fixture.dot_git.clone(),
        fixture.dot_git.join("seeddesk/x"),
        fixture.home.join(".local/share/seeddesk/app-data/a"),
        fixture.runtime.clone(),
        fixture.runtime.join("pulse"),
    ] {
        let (standing, err) = places.standing(&walk(&store));
        assert!(err.is_none(), "{}: {err:?}", store.display());
        assert!(
            matches!(standing, Standing::Store(_)),
            "{} -> {standing:?}",
            store.display()
        );
    }

    for holder in [
        fixture.checkout.clone(),
        fixture.projects.clone(),
        fixture.root.clone(),
        fixture.home.clone(),
        fixture.home.join(".config"),
        fixture.home.join(".cache"),
    ] {
        let (standing, err) = places.standing(&walk(&holder));
        assert!(err.is_none(), "{}: {err:?}", holder.display());
        assert!(
            matches!(standing, Standing::HoldsStore(_)),
            "{} -> {standing:?}",
            holder.display()
        );
    }

    for checkout_item in [
        fixture.checkout.join("src"),
        fixture.checkout.join("src/main.rs"),
    ] {
        let (standing, err) = places.standing(&walk(&checkout_item));
        assert!(err.is_none(), "{}: {err:?}", checkout_item.display());
        assert_eq!(standing, Standing::Checkout, "{}", checkout_item.display());
    }

    for free in [
        fixture.projects.join("other"),
        fixture.projects.join("other/readme.txt"),
        fixture.home.join("Documents"),
        fixture.home.join("Documents/note.txt"),
    ] {
        let (standing, err) = places.standing(&walk(&free));
        assert!(err.is_none(), "{}: {err:?}", free.display());
        assert_eq!(standing, Standing::Free, "{}", free.display());
    }

    let real_paths = places.real_paths();
    for expected in [
        &fixture.dot_git,
        &fixture.worktrees,
        &fixture.home.join(".config/seeddesk"),
        &fixture.home.join(".local/share/seeddesk"),
        &fixture.runtime,
        &fixture.checkout,
    ] {
        assert!(
            real_paths.contains(expected),
            "missing {} in {real_paths:?}",
            expected.display()
        );
    }
    assert!(
        !real_paths.contains(&fixture.projects.join(QUARANTINE_STORAGE_ROOT_NAME)),
        "nonexistent quarantine folder must not appear in real_paths"
    );
}

#[test]
fn a_file_saved_in_the_checkouts_top_folder_is_the_checkouts_and_beside_it_is_free() {
    seeddesk_test_seal::seal_test!();
    let fixture = SessionFixture::new();
    let (places, errors) = fixture.places();
    assert!(errors.is_empty(), "{errors:?}");
    let saved_in = |folder: &Path| {
        let (standing, err) = places.standing_of_file_in(&walk(folder));
        assert!(err.is_none(), "{}: {err:?}", folder.display());
        standing
    };

    for folder in [fixture.checkout.clone(), fixture.checkout.join("src")] {
        assert_eq!(
            saved_in(&folder),
            Standing::Checkout,
            "{}",
            folder.display()
        );
    }
    for folder in [
        fixture.dot_git.clone(),
        fixture.home.join(".config/seeddesk"),
        fixture.home.join(".local/share/seeddesk/app-data/a"),
        fixture.worktrees.clone(),
    ] {
        let standing = saved_in(&folder);
        assert!(
            matches!(standing, Standing::Store(_)),
            "{} -> {standing:?}",
            folder.display()
        );
    }
    // Folders that merely hold the checkout or a store.
    for folder in [
        fixture.projects.clone(),
        fixture.root.clone(),
        fixture.home.clone(),
        fixture.home.join(".config"),
        fixture.projects.join("other"),
    ] {
        assert_eq!(saved_in(&folder), Standing::Free, "{}", folder.display());
    }
}

#[test]
fn two_missing_levels_below_an_existing_ancestor_mark_that_ancestor_as_holding_a_store() {
    seeddesk_test_seal::seal_test!();
    let temp = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap().join("home");
    fs::create_dir_all(home.join(".local")).unwrap();
    let (places, errors) = ProtectedPlaces::new(&home, &[], None);
    assert!(errors.is_empty(), "{errors:?}");
    let (standing, err) = places.standing(&walk(&home.join(".local")));
    assert!(err.is_none());
    assert!(matches!(standing, Standing::HoldsStore(_)), "{standing:?}");
}

#[test]
fn mutator_settings_bases_and_malformed_settings_behave_as_specified() {
    seeddesk_test_seal::seal_test!();
    let fixture = SessionFixture::new();
    let with_storage = fixture.root.join("extra-with-storage");
    let without_storage = fixture.root.join("extra-without-storage");
    fs::create_dir_all(with_storage.join(MUTATOR_WORKTREE_STORAGE_ROOT_NAME)).unwrap();
    fs::create_dir_all(&without_storage).unwrap();

    let settings_path = fixture.dot_git.join("seeddesk/mutator-settings.json");
    seeddesk_atomic_file::write(
        &settings_path,
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "worktree_storage_bases": [&with_storage, &without_storage],
        }))
        .unwrap(),
    )
    .unwrap();

    let (places, errors) = fixture.places();
    assert!(errors.is_empty(), "{errors:?}");
    for base in [&with_storage, &without_storage] {
        let (standing, err) = places.standing(&walk(base));
        assert!(err.is_none());
        assert!(
            matches!(standing, Standing::HoldsStore(_)),
            "{} -> {standing:?}",
            base.display()
        );
    }

    // Malformed settings report one error while keeping fixed places active.
    seeddesk_atomic_file::write(&settings_path, b"{not valid json").unwrap();
    let (places, errors) = fixture.places();
    assert_eq!(errors.len(), 1, "{errors:?}");
    let (standing, err) = places.standing(&walk(&fixture.dot_git));
    assert!(err.is_none());
    assert!(matches!(standing, Standing::Store(_)));
}

#[test]
fn location_records_and_merge_manager_records_cover_removed_storage_bases() {
    seeddesk_test_seal::seal_test!();
    let fixture = SessionFixture::new();
    let locations = fixture.dot_git.join("seeddesk").join(LOCATION_DIRECTORY);
    fs::create_dir_all(&locations).unwrap();

    let removed_base = fixture.root.join("removed-base");
    let removed_storage = removed_base.join(MUTATOR_WORKTREE_STORAGE_ROOT_NAME);
    let chat_folder = removed_storage.join("SeedDesk/chat-1-0123456789abcdef0123456789abcdef");
    fs::create_dir_all(&chat_folder).unwrap();
    let chat_file = chat_folder.join("file.txt");
    seeddesk_atomic_file::write(&chat_file, b"chat").unwrap();
    seeddesk_atomic_file::write(
        locations.join("0123456789abcdef0123456789abcdef.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "worktree": &chat_folder,
            "placed": true,
        }))
        .unwrap(),
    )
    .unwrap();

    // Dot-prefixed temporary files are ignored.
    seeddesk_atomic_file::write(locations.join(".tmp.json"), b"not json").unwrap();

    // Merge Manager record in a second removed base.
    let mm_base = fixture.root.join("mm-base");
    let mm_storage = mm_base.join(MUTATOR_WORKTREE_STORAGE_ROOT_NAME);
    let mm_dest = mm_storage.join("integration-worktree");
    fs::create_dir_all(&mm_dest).unwrap();
    let mm_dir = fixture.dot_git.join("seeddesk/merge-manager");
    fs::create_dir_all(&mm_dir).unwrap();
    seeddesk_atomic_file::write(
        mm_dir.join("integration-storage.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "destination": &mm_dest,
        }))
        .unwrap(),
    )
    .unwrap();

    // Gone storage adds nothing; its parent stays Free.
    let gone_base = fixture.root.join("gone-base");
    fs::create_dir_all(&gone_base).unwrap();
    seeddesk_atomic_file::write(
        locations.join("fedcba9876543210fedcba9876543210.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "worktree": gone_base.join(MUTATOR_WORKTREE_STORAGE_ROOT_NAME).join("SeedDesk/chat-2-fedcba9876543210fedcba9876543210"),
        }))
        .unwrap(),
    )
    .unwrap();

    let (places, errors) = fixture.places();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(matches!(
        places.standing(&walk(&removed_base)),
        (Standing::HoldsStore(_), None)
    ));
    assert!(matches!(
        places.standing(&walk(&chat_folder)),
        (Standing::Store(_), None)
    ));
    assert!(matches!(
        places.standing(&walk(&chat_file)),
        (Standing::Store(_), None)
    ));
    assert!(matches!(
        places.standing(&walk(&mm_base)),
        (Standing::HoldsStore(_), None)
    ));
    assert!(matches!(
        places.standing(&walk(&mm_dest)),
        (Standing::Store(_), None)
    ));
    assert_eq!(places.standing(&walk(&gone_base)).0, Standing::Free);

    // One malformed record beside a good one gives one error, and the good one
    // still counts. A single file elsewhere reads no record and gives no error.
    seeddesk_atomic_file::write(locations.join("bad.json"), b"broken").unwrap();
    let (standing, err) = places.standing(&walk(&removed_base));
    assert!(matches!(standing, Standing::HoldsStore(_)));
    assert!(err.is_some());
    assert!(
        format!("{:#}", err.unwrap()).contains('1'),
        "error should name the count of bad records"
    );

    let (file_standing, file_err) =
        places.standing(&walk(&fixture.home.join("Documents/note.txt")));
    assert_eq!(file_standing, Standing::Free);
    assert!(
        file_err.is_none(),
        "a single file outside a worktree storage must not read location records"
    );
    let (chat_file_standing, chat_file_err) = places.standing(&walk(&chat_file));
    assert!(matches!(chat_file_standing, Standing::Store(_)));
    assert!(chat_file_err.is_some());
}

#[test]
fn links_to_checkout_and_home_stores_protect_holders_and_targets() {
    seeddesk_test_seal::seal_test!();
    let fixture = SessionFixture::new();

    // Checkout given through a link in another folder.
    let link_dir = fixture.root.join("shortcut-holder");
    fs::create_dir(&link_dir).unwrap();
    let checkout_link = link_dir.join("SeedDesk-link");
    symlink(&fixture.checkout, &checkout_link).unwrap();
    let (places, errors) = ProtectedPlaces::new(
        &fixture.home,
        std::slice::from_ref(&fixture.runtime),
        Some(&checkout_link),
    );
    assert!(errors.is_empty(), "{errors:?}");
    assert!(matches!(
        places.standing(&walk(&fixture.worktrees)).0,
        Standing::Store(_)
    ));
    assert!(matches!(
        places.standing(&walk(&link_dir)).0,
        Standing::HoldsStore(_)
    ));

    // home/.config/seeddesk as a link to a folder elsewhere (existing, then gone).
    fs::remove_dir_all(fixture.home.join(".config/seeddesk")).unwrap();
    let external_parent = fixture.root.join("external-state");
    let external_target = external_parent.join("seeddesk");
    fs::create_dir_all(&external_target).unwrap();
    symlink(&external_target, fixture.home.join(".config/seeddesk")).unwrap();

    let (places, _) = fixture.places();
    assert!(matches!(
        places.standing(&walk(&external_target)).0,
        Standing::Store(_)
    ));
    assert!(matches!(
        places
            .standing(&walk(&fixture.home.join(".config/seeddesk")))
            .0,
        Standing::Store(_)
    ));
    assert!(matches!(
        places.standing(&walk(&external_parent)).0,
        Standing::HoldsStore(_)
    ));
    assert!(matches!(
        places.standing(&walk(&fixture.home.join(".config"))).0,
        Standing::HoldsStore(_)
    ));

    // When the target of that link is gone, both holders still count.
    fs::remove_dir_all(&external_target).unwrap();
    let (places, _) = fixture.places();
    assert!(matches!(
        places.standing(&walk(&external_parent)).0,
        Standing::HoldsStore(_)
    ));
    assert!(matches!(
        places.standing(&walk(&fixture.home.join(".config"))).0,
        Standing::HoldsStore(_)
    ));

    // home/.config as a link to home/dotfiles/config.
    let dotfiles = fixture.home.join("dotfiles");
    fs::create_dir_all(dotfiles.join("config/seeddesk")).unwrap();
    fs::create_dir_all(dotfiles.join("config/nvim")).unwrap();
    fs::create_dir_all(dotfiles.join("zsh")).unwrap();
    fs::remove_dir_all(fixture.home.join(".config")).unwrap();
    symlink(dotfiles.join("config"), fixture.home.join(".config")).unwrap();

    let (places, _) = fixture.places();
    assert!(matches!(
        places.standing(&walk(&dotfiles)).0,
        Standing::HoldsStore(_)
    ));
    assert!(matches!(
        places.standing(&walk(&dotfiles.join("config"))).0,
        Standing::HoldsStore(_)
    ));
    assert_eq!(
        places.standing(&walk(&dotfiles.join("zsh"))).0,
        Standing::Free
    );
    assert_eq!(
        places.standing(&walk(&dotfiles.join("config/nvim"))).0,
        Standing::Free
    );
}

#[test]
fn git_pointer_file_with_gitdir_and_commondir_marks_both_stores_and_checkout_root() {
    seeddesk_test_seal::seal_test!();
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();

    // Absolute gitdir with relative commondir `../..`.
    let common = root.join("main.git");
    let gitdir = common.join("worktrees/SeedDesk");
    fs::create_dir_all(&gitdir).unwrap();
    seeddesk_atomic_file::write(gitdir.join("commondir"), b"../..\n").unwrap();

    let parent = root.join("work");
    let checkout = parent.join("SeedDesk");
    fs::create_dir_all(&checkout).unwrap();
    seeddesk_atomic_file::write(
        checkout.join(".git"),
        format!("gitdir: {}\n", gitdir.display()).as_bytes(),
    )
    .unwrap();

    let (places, errors) = ProtectedPlaces::new(&home, &[], Some(&checkout));
    assert!(errors.is_empty(), "{errors:?}");
    assert!(matches!(
        places.standing(&walk(&gitdir)).0,
        Standing::Store(_)
    ));
    assert!(matches!(
        places.standing(&walk(&common)).0,
        Standing::Store(_)
    ));
    assert_eq!(places.standing(&walk(&checkout)).0, Standing::Checkout);
    assert!(matches!(
        places.standing(&walk(&parent)).0,
        Standing::HoldsStore(_)
    ));

    // Relative gitdir `../.git/modules/SeedDesk`.
    let sub_root = root.join("super");
    let module_common = sub_root.join(".git");
    let module_gitdir = module_common.join("modules/SeedDesk");
    fs::create_dir_all(&module_gitdir).unwrap();
    seeddesk_atomic_file::write(module_gitdir.join("commondir"), b"../..\n").unwrap();
    let sub_checkout = sub_root.join("SeedDesk");
    fs::create_dir_all(&sub_checkout).unwrap();
    seeddesk_atomic_file::write(
        sub_checkout.join(".git"),
        b"gitdir: ../.git/modules/SeedDesk\n",
    )
    .unwrap();

    let (places, errors) = ProtectedPlaces::new(&home, &[], Some(&sub_checkout));
    assert!(errors.is_empty(), "{errors:?}");
    assert!(matches!(
        places.standing(&walk(&module_gitdir)).0,
        Standing::Store(_)
    ));
    assert!(matches!(
        places.standing(&walk(&module_common)).0,
        Standing::Store(_)
    ));
    assert_eq!(places.standing(&walk(&sub_checkout)).0, Standing::Checkout);
    assert!(matches!(
        places.standing(&walk(&sub_root)).0,
        Standing::HoldsStore(_)
    ));
}

#[test]
fn standing_serializes_without_paths() {
    seeddesk_test_seal::seal_test!();
    for (value, json, roundtripped) in [
        (
            Standing::Store(PathBuf::from("/secret/path")),
            "\"store\"",
            Standing::Store(PathBuf::new()),
        ),
        (
            Standing::HoldsStore(PathBuf::from("/secret/path")),
            "\"holds_store\"",
            Standing::HoldsStore(PathBuf::new()),
        ),
        (Standing::Checkout, "\"checkout\"", Standing::Checkout),
        (Standing::Free, "\"free\"", Standing::Free),
    ] {
        let encoded = serde_json::to_string(&value).unwrap();
        assert_eq!(encoded, json);
        assert_eq!(
            serde_json::from_str::<Standing>(&encoded).unwrap(),
            roundtripped
        );
    }
}
