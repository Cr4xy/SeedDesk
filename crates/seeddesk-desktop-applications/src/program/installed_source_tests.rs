use super::*;
use crate::program::{self, INDEX, PREFETCH};
use std::{cell::Cell, io::Write, os::unix::fs::PermissionsExt, sync::mpsc::sync_channel};

const NATIVE: &str = "/usr/bin/true";

#[track_caller]
fn install(root: &Path, reference: &str, text: &str) {
    let path = root.join(reference);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, text).unwrap();
}

fn text(name: &str) -> String {
    format!("[Desktop Entry]\nType=Application\nName={name}\nExec={NATIVE} %U\n")
}

fn index(roots: &[PathBuf]) -> program::Index {
    let mut index = program::scan_with_context(roots, &[], &[]);
    index.directories.clear();
    index
}

fn adopt(roots: &[PathBuf]) {
    program::install_synchronous_index(index(roots));
}

fn adopt_search(root: &Path, search: &[PathBuf]) {
    let mut index = program::scan_with_context(&[root.to_owned()], search, &[]);
    index.directories.clear();
    program::install_synchronous_index(index);
}

#[track_caller]
fn install_reader(root: &Path, body: &str) -> SelectedApplication {
    install(root, "Org.Reader.desktop", body);
    adopt(&[root.to_owned()]);
    program::cached_entry_source("Org.Reader").unwrap()
}

#[track_caller]
fn selected(root: &Path) -> SelectedApplication {
    install(root, "Org.Reader.desktop", &text("Reader"));
    adopt(&[root.to_owned()]);
    program::cached_entry_source("Org.Reader.desktop").unwrap()
}

fn receipt(root: &Path) -> program::PrefetchedCatalog {
    let index = index(&[root.to_owned()]);
    let catalog = program::catalog_from_index_in(&index, &[]);
    program::PrefetchedCatalog { index, catalog }
}

#[track_caller]
fn assert_prepare_refused(selected: SelectedApplication, reason: &str) {
    assert!(
        selected.prepare_with(|_| panic!("{reason}")).is_err(),
        "{reason}"
    );
}

#[test]
fn source_selection_preserves_priority_case_and_relative_reference() {
    let _held = program::hold_test_catalog();
    let high = tempfile::tempdir().unwrap();
    let low = tempfile::tempdir().unwrap();
    install(high.path(), "Tools/Org.Reader.desktop", &text("Preferred"));
    install(low.path(), "Tools/org.reader.desktop", &text("Fallback"));
    adopt(&[high.path().to_owned(), low.path().to_owned()]);
    let first = program::cached_entry_source("Tools-Org.Reader.desktop").unwrap();
    assert_eq!(first.application().name, "Preferred");
    assert_eq!(first.application().desktop_id, "Tools-Org.Reader");
    assert_eq!(first.source().root(), high.path());
    assert_eq!(
        first.source().reference(),
        Path::new("Tools/Org.Reader.desktop")
    );
    assert_eq!(
        first.source().path(),
        high.path().join("Tools/Org.Reader.desktop")
    );
    assert_eq!(
        program::cached_entry_source("Tools-Org.Reader"),
        Some(first.clone())
    );
    assert!(program::cached_entry_source("tools-org.reader.desktop").is_none());
    assert!(program::cached_entry_source("Org.Reader.desktop").is_none());
    adopt(&[low.path().to_owned(), high.path().to_owned()]);
    let second = program::cached_entry_source("Tools-org.reader").unwrap();
    assert_eq!(second.application().name, "Fallback");
    assert_ne!(
        first.source().installation_key(),
        second.source().installation_key()
    );
    assert_eq!(first.source().installation_key().len(), 82);
}

#[test]
fn source_revision_covers_exact_raw_bytes_independent_of_location_key() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let before = selected(root.path());
    let a = format!("{}# first\n", text("Reader"));
    let b = format!("{}# other\n", text("Reader"));
    assert_eq!(a.len(), b.len());
    let a = install_reader(root.path(), &a);
    let b = install_reader(root.path(), &b);
    assert_eq!(a.application(), b.application());
    assert_eq!(
        before.source().installation_key(),
        a.source().installation_key()
    );
    assert_eq!(a.source().installation_key(), b.source().installation_key());
    assert_ne!(
        before.source().content_revision(),
        a.source().content_revision()
    );
    assert_ne!(a.source().content_revision(), b.source().content_revision());
    assert_eq!(b.source().content_revision().len(), 64);
    assert_ne!(
        a.declaration_for_launch().unwrap().source_key,
        b.declaration_for_launch().unwrap().source_key
    );
    // A same-text reinstall has a different selected inode even though the
    // stable location and exact raw bytes remain the same.
    let reinstalled = install_reader(root.path(), &format!("{}# other\n", text("Reader")));
    assert_eq!(
        b.source().installation_key(),
        reinstalled.source().installation_key()
    );
    assert_eq!(
        b.source().content_revision(),
        reinstalled.source().content_revision()
    );
    assert_ne!(
        b.declaration_for_launch().unwrap().source_key,
        reinstalled.declaration_for_launch().unwrap().source_key
    );
    let again = reinstalled.clone().prepare_native().unwrap();
    assert_eq!(
        again.declaration().source_key,
        reinstalled.declaration_for_launch().unwrap().source_key
    );
}

#[test]
fn cached_source_lookup_keeps_recipe_correlation_without_filesystem_reads() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let selected = selected(root.path());
    let declaration = selected.declaration_for_launch().cloned().unwrap();
    fs::remove_file(selected.source().path()).unwrap();
    fs::remove_dir(root.path()).unwrap();
    assert_eq!(
        program::cached_entry_source("Org.Reader"),
        Some(selected.clone())
    );
    assert_eq!(
        program::cached_entry_launch("Org.Reader").as_ref(),
        Some(selected.application())
    );
    assert_eq!(
        program::cached_entry_source("Org.Reader")
            .unwrap()
            .declaration_for_launch(),
        Some(&declaration)
    );
    assert!(program::cached_entry_source("org.reader").is_none());
    assert!(selected.prepare_native().is_err());
}

#[test]
fn hidden_unclassified_and_ambiguous_sources_have_no_stronger_lookup() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    for (id, entry, ordinary) in [
        ("hidden", format!("{}Hidden=true\n", text("Hidden")), false),
        (
            "unclassified",
            format!("[Desktop Entry]\nName=Legacy\nExec={NATIVE}\n"),
            true,
        ),
        (
            "duplicate",
            format!("{}Exec={NATIVE} --last\n", text("Duplicate")),
            true,
        ),
        (
            "group",
            format!("{}[Desktop Entry]\nName=Other\n", text("Group")),
            true,
        ),
        (
            "other-desktop",
            format!("{}OnlyShowIn=Other;\n", text("Other")),
            true,
        ),
    ] {
        install(root.path(), &format!("{id}.desktop"), &entry);
        adopt(&[root.path().to_owned()]);
        assert_eq!(program::cached_entry_launch(id).is_some(), ordinary, "{id}");
        assert!(program::cached_entry_source(id).is_none(), "{id}");
    }
}

#[test]
fn changed_deleted_and_replaced_sources_refuse_native_preparation() {
    let _held = program::hold_test_catalog();
    for change in ["changed", "deleted", "replaced", "symlink"] {
        let root = tempfile::tempdir().unwrap();
        let selected = selected(root.path());
        match change {
            "changed" => {
                // Deliberately mutate the same inode with the same length.
                // Replacement is exercised separately below.
                let mut file = OpenOptions::new()
                    .write(true)
                    .open(selected.source().path())
                    .unwrap();
                file.write_all(text("Writer").as_bytes()).unwrap();
            }
            "deleted" => fs::remove_file(selected.source().path()).unwrap(),
            "replaced" => install(root.path(), "Org.Reader.desktop", &text("Reader")),
            "symlink" => {
                let target = root.path().join("other");
                seeddesk_atomic_file::write(&target, text("Reader")).unwrap();
                fs::remove_file(selected.source().path()).unwrap();
                std::os::unix::fs::symlink(target, selected.source().path()).unwrap();
            }
            _ => unreachable!(),
        }
        assert_prepare_refused(
            selected,
            &format!("stale source reached image prepare: {change}"),
        );
    }
}

#[test]
fn native_preparation_rechecks_source_after_image_pinning() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let selected = selected(root.path());
    let error = selected
        .prepare_with(|executable| {
            let pinned = pin_native(executable)?;
            install(root.path(), "Org.Reader.desktop", &text("Writer"));
            Ok(pinned)
        })
        .unwrap_err();
    assert!(error.to_string().contains("source changed"), "{error:#}");
}

#[test]
fn native_preparation_refuses_unsupported_recipes() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let base = selected(root.path());
    for exec in [
        "",
        "true",
        "relative/path",
        "/bin/sh script",
        "/usr/bin/python3 script",
        "/usr/bin/env true",
        "/usr/bin/flatpak run org.example.App",
        "/lib64/ld-linux-x86-64.so.2 /usr/bin/true",
        "/usr/bin/gio launch app.desktop",
        "/usr/bin/true \"unterminated",
        "/usr/bin/true %z",
        "\"/usr/bin/true\"",
        "/usr/bin/true $VARIABLE",
    ] {
        let mut selected = base.clone();
        selected.application.exec = exec.to_owned();
        selected.application.command =
            program::exec_arguments(exec, selected.application.exec_context());
        assert_prepare_refused(selected, &format!("unsupported Exec reached pin: {exec}"));
    }
    for metadata in [
        "Terminal=true\n",
        "X-Flatpak=org.example.Reader\n",
        "X-Flatpak=invalid\n",
        "Path=/tmp\n",
        "ExecArg=--execute\n",
    ] {
        let selected = install_reader(root.path(), &format!("{}{metadata}", text("Reader")));
        assert_prepare_refused(
            selected,
            &format!("unsupported metadata reached pin: {metadata}"),
        );
    }
    let bus_only = install_reader(
        root.path(),
        "[Desktop Entry]\nType=Application\nName=Reader\nDBusActivatable=true\n",
    );
    assert_eq!(
        bus_only.application().dbus_name.as_deref(),
        Some("Org.Reader")
    );
    assert_prepare_refused(bus_only, "D-Bus-only recipe has no declared Exec image");
    // D-Bus keeps the ordinary recipe catalogued even when its explicit bare
    // image cannot be found. Preparation must not invent a search fallback.
    install(
        root.path(),
        "Org.Reader.desktop",
        "[Desktop Entry]\nType=Application\nName=Reader\nDBusActivatable=true\nExec=true %U\n",
    );
    adopt_search(root.path(), &[]);
    assert_prepare_refused(
        program::cached_entry_source("Org.Reader").unwrap(),
        "empty captured search has no native candidate",
    );
    let shadow = root.path().join("shadow");
    fs::create_dir(&shadow).unwrap();
    let mutable_native = shadow.join("true");
    fs::copy(NATIVE, &mutable_native).unwrap();
    fs::set_permissions(&mutable_native, fs::Permissions::from_mode(0o755)).unwrap();
    let search = [shadow, PathBuf::from("/usr/bin")];
    adopt_search(root.path(), &search);
    let first = program::cached_entry_source("Org.Reader").unwrap();
    assert_eq!(first.executable_search(), search);
    assert!(
        matches!(
            first.declaration_for_launch().map(|d| &d.expected),
            Some(ExpectedImage::System { revision: None, .. })
        ),
        "a mutable shadow must not add an exact-image precondition to its ordinary launch"
    );
    let probed_first = Cell::new(false);
    assert!(
        first
            .prepare_with(|candidate| {
                assert_eq!(Path::new(candidate), mutable_native);
                probed_first.set(true);
                pin_native(candidate)
            })
            .is_err(),
        "an identical native image in a mutable first candidate cannot fall through to /usr/bin"
    );
    assert!(probed_first.get());
    // Existing launch semantics skip a non-executable earlier file.
    fs::set_permissions(&mutable_native, fs::Permissions::from_mode(0o644)).unwrap();
    adopt_search(root.path(), &search);
    assert_eq!(
        program::cached_entry_source("Org.Reader")
            .unwrap()
            .prepare_native()
            .unwrap()
            .executable(),
        system_executables::resolved_system_executable(NATIVE, "test fixture").unwrap()
    );
    for limit in ["arguments", "bytes"] {
        let mut selected = base.clone();
        if limit == "arguments" {
            selected
                .application
                .command
                .resize(MAX_NATIVE_ARGUMENTS + 1, "argument".to_owned());
        } else {
            selected.application.exec = "a".repeat(MAX_NATIVE_EXEC_BYTES + 1);
        }
        assert_prepare_refused(selected, "unbounded native recipe reached pin");
    }
    let script = root.path().join("script");
    seeddesk_atomic_file::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let script_source = install_reader(
        root.path(),
        &format!(
            "[Desktop Entry]\nType=Application\nName=Script\nExec={}\n",
            script.display()
        ),
    );
    assert!(script_source.prepare_native().is_err());
    assert!(matches!(
        program::cached_entry_source("Org.Reader")
            .unwrap()
            .declaration_for_launch()
            .map(|d| &d.expected),
        Some(ExpectedImage::System { revision: None, .. })
    ));
}

#[test]
fn protected_native_preparation_returns_exact_pinned_image_metadata() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let selected = selected(root.path());
    let initial_key = selected
        .declaration_for_launch()
        .unwrap()
        .source_key
        .clone();
    assert_ne!(initial_key, selected.source().installation_key());
    let prepared = selected.clone().prepare_native().unwrap();
    let canonical = system_executables::resolved_system_executable(NATIVE, "test fixture").unwrap();
    let primitive = PinnedSystemImage::open(NATIVE, None).unwrap();
    let canonical_str = canonical.to_str().unwrap().to_owned();
    assert_eq!(
        selected.declaration_for_launch(),
        Some(&LaunchImageDeclaration {
            source_key: initial_key.clone(),
            expected: ExpectedImage::System {
                executable: canonical_str.clone(),
                revision: None,
            },
        })
    );
    assert_eq!(prepared.selected(), &selected);
    assert_eq!(prepared.executable(), canonical);
    assert_eq!(prepared.revision(), primitive.revision());
    assert_eq!(
        (
            prepared.image().device(),
            prepared.image().inode(),
            prepared.image().file().metadata().unwrap().ino()
        ),
        (primitive.device(), primitive.inode(), primitive.inode())
    );
    assert_eq!(
        prepared.declaration(),
        &LaunchImageDeclaration {
            source_key: initial_key,
            expected: ExpectedImage::System {
                executable: canonical_str,
                revision: Some(primitive.revision().clone()),
            },
        }
    );
    // This is expected-image matcher metadata only: no caller/process fact,
    // notification grant, launch, action or token has been manufactured.
    prepared.declaration().validate().unwrap();

    let bus_selected = install_reader(
        root.path(),
        &format!("{}DBusActivatable=true\n", text("Reader")),
    );
    assert_eq!(
        bus_selected.application().dbus_name.as_deref(),
        Some("Org.Reader")
    );
    let bus_prepared = bus_selected.clone().prepare_native().unwrap();
    assert_eq!(bus_prepared.selected(), &bus_selected);
    assert_eq!(bus_prepared.executable(), canonical);
    assert_eq!(bus_prepared.revision(), primitive.revision());
    assert_eq!(
        bus_prepared.declaration().expected,
        prepared.declaration().expected
    );
    assert_ne!(
        bus_prepared.declaration().source_key,
        prepared.declaration().source_key
    );
    assert_ne!(
        bus_selected.source().content_revision(),
        selected.source().content_revision()
    );

    install(
        root.path(),
        "Org.Reader.desktop",
        "[Desktop Entry]\nType=Application\nName=Reader\nDBusActivatable=true\nExec=true %U\n",
    );
    let search = [
        root.path().join("absent"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ];
    adopt_search(root.path(), &search);
    let bare = program::cached_entry_source("Org.Reader").unwrap();
    assert_eq!(bare.executable_search(), search);
    let prepared_bare = bare.clone().prepare_native().unwrap();
    assert_eq!(prepared_bare.executable(), canonical);
    assert_eq!(prepared_bare.revision(), primitive.revision());
    adopt_search(
        root.path(),
        &[PathBuf::from("/bin"), PathBuf::from("/usr/bin")],
    );
    let reordered = program::cached_entry_source("Org.Reader").unwrap();
    assert_eq!(bare.application(), reordered.application());
    assert_eq!(bare.source(), reordered.source());
    assert_ne!(
        bare.declaration_for_launch().unwrap().source_key,
        reordered.declaration_for_launch().unwrap().source_key
    );
    assert_ne!(
        bare, reordered,
        "completion equality includes exact ordered scanner search context"
    );
}

#[test]
fn selected_source_bounds_and_consistency_fail_closed() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source.desktop");
    seeddesk_atomic_file::write(&path, text("Reader")).unwrap();
    let (original, inconsistent) = read_selected_bytes_with(&path, || {
        seeddesk_atomic_file::write(&path, text("Writer")).unwrap();
    })
    .unwrap();
    assert_eq!(original, text("Reader").as_bytes());
    assert!(
        inconsistent.is_none(),
        "the bytes can feed ordinary parsing but cannot acquire a stronger facet"
    );
    let (ordinary, _) = program::parse(std::str::from_utf8(&original).unwrap()).unwrap();
    assert_eq!(
        program::launchable_in(&ordinary, &[]).unwrap().name,
        "Reader"
    );
    let (bytes, consistency) = read_selected_bytes(&path).unwrap();
    let consistency = consistency.unwrap();
    let long_id = "a".repeat(MAX_DESKTOP_ID_BYTES + 1);
    let oversized_bytes = vec![0; MAX_SOURCE_BYTES + 1];
    for (dir, id, content) in [
        (root.path(), long_id.as_str(), bytes.as_slice()),
        (Path::new("relative"), "Reader", bytes.as_slice()),
        (root.path(), "Reader", oversized_bytes.as_slice()),
    ] {
        assert!(
            InstalledSource::from_read(dir, &path, id, content, consistency.clone(), true)
                .is_none()
        );
    }
    let source =
        InstalledSource::from_read(root.path(), &path, "Reader", &bytes, consistency, true)
            .unwrap();
    let changed_mode = fs::metadata(&path).unwrap().permissions().mode() ^ 0o100;
    fs::set_permissions(&path, fs::Permissions::from_mode(changed_mode)).unwrap();
    assert!(source.ensure_current().is_err());
    seeddesk_atomic_file::write(&path, &oversized_bytes).unwrap();
    assert!(read_selected_bytes(&path).is_err());
    assert!(read_selected_bytes(root.path()).is_err());
    assert!(bounded_executable_search(&[]).is_some());
    let long_dir = format!("/{}", "a".repeat(MAX_SOURCE_PATH_BYTES));
    for invalid in [
        "relative",
        "/usr/./bin",
        "/usr//bin",
        "/usr/../bin",
        &long_dir,
    ] {
        assert!(bounded_executable_search(&[PathBuf::from(invalid)]).is_none());
    }
    let oversized = vec![PathBuf::from("/usr/bin"); MAX_EXECUTABLE_SEARCH_DIRECTORIES + 1];
    assert!(bounded_executable_search(&oversized).is_none());
    install(root.path(), "Org.Reader.desktop", &text("Reader"));
    adopt_search(root.path(), &oversized);
    assert!(program::cached_entry_launch("Org.Reader").is_some());
    assert!(
        program::cached_entry_source("Org.Reader").is_none(),
        "invalid search context refuses the entire stronger facet without truncation"
    );
}

#[test]
fn catalog_invalidation_discards_old_scan_and_coalesces_repeated_requests() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let original = selected(root.path());
    let original_counter = program::catalog_revision();
    let stale = receipt(root.path());
    let (old_sender, old_receiver) = sync_channel(1);
    PREFETCH.with(|held| *held.borrow_mut() = Some(old_receiver));
    install(root.path(), "Org.Reader.desktop", &text("Fresh"));
    assert!(program::poll_catalog_prefetch());
    assert!(
        program::INVALIDATION.with(|held| held.get().rescan_needed),
        "the production observer fences the already-running scan"
    );
    assert!(program::cached_entry_source("Org.Reader").is_none());
    for _ in 0..8 {
        program::invalidate_catalog_with(|| panic!("invalidation spawned over an active scan"));
    }
    assert!(program::cached_entry_source("Org.Reader").is_none());
    assert_eq!(
        program::cached_entry_launch("Org.Reader").as_ref(),
        Some(original.application())
    );
    assert!(program::poll_catalog_prefetch_with(|| panic!(
        "empty receipt released its slot"
    )));
    old_sender.send(stale).unwrap();
    let fresh = receipt(root.path());
    let (fresh_sender, fresh_receiver) = sync_channel(1);
    let starts = Cell::new(0);
    assert!(program::poll_catalog_prefetch_with(|| {
        starts.set(starts.get() + 1);
        Some(fresh_receiver)
    }));
    assert_eq!(starts.get(), 1);
    assert_eq!(
        program::catalog_revision(),
        original_counter,
        "stale receipt was never adopted"
    );
    assert!(program::cached_entry_source("Org.Reader").is_none());
    fresh_sender.send(fresh).unwrap();
    assert!(!program::poll_catalog_prefetch_with(|| panic!(
        "fresh adoption started another scan"
    )));
    assert!(!program::catalog_refresh_pending());
    assert_eq!(
        program::cached_entry_source("Org.Reader")
            .unwrap()
            .application()
            .name,
        "Fresh"
    );
    assert!(INDEX.with(|held| held.borrow().as_ref().unwrap().handlers.len() == 1));
}

#[test]
fn catalog_invalidation_recovers_from_disconnect_and_spawn_failure() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    selected(root.path());
    program::invalidate_catalog_with(|| None);
    assert!(program::catalog_refresh_pending());
    assert!(program::cached_entry_source("Org.Reader").is_none());
    assert!(program::poll_catalog_prefetch_with(|| None));
    let (sender, receiver) = sync_channel(1);
    program::invalidate_catalog_with(|| Some(receiver));
    drop(sender);
    assert!(program::poll_catalog_prefetch_with(|| None));
    assert!(program::cached_entry_source("Org.Reader").is_none());
    let fresh = receipt(root.path());
    let (sender, receiver) = sync_channel(1);
    sender.send(fresh).unwrap();
    assert!(program::poll_catalog_prefetch_with(|| Some(receiver)));
    assert!(!program::poll_catalog_prefetch_with(|| panic!(
        "fresh scan should adopt"
    )));
    assert!(program::cached_entry_source("Org.Reader").is_some());
}
