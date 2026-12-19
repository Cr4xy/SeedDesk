use super::super::tests::assert_err_contains;
use super::super::{Published, ThemeName, MAX_NAME_BYTES, SHIPPED};
use super::*;

fn entry(repository: &str, id: &str) -> RepositoryTheme {
    let mut theme = Theme::original();
    theme.name = id.into();
    RepositoryTheme {
        request: None,
        repository: repository.into(),
        id: id.into(),
        commit: "a".repeat(40),
        theme,
    }
}
fn installed(entries: Vec<RepositoryTheme>) -> RepositoryThemes {
    RepositoryThemes {
        schema: CATALOGUE_SCHEMA,
        themes: entries,
    }
}
fn preview(entries: Vec<RepositoryTheme>, removed: Vec<String>) -> ThemePreview {
    ThemePreview {
        schema: CATALOGUE_SCHEMA,
        owner: "b".repeat(32),
        themes: entries,
        removed,
    }
}

#[test]
fn qualified_references_preserve_local_source_names_and_bound_saved_names() {
    let local = "x".repeat(MAX_NAME_BYTES);
    assert!(ThemeName::new(&local).is_ok());
    assert!(ThemeName::new(&format!("{local}x")).is_err());
    let longest = reference(&local, &local).unwrap();
    let saved = ThemeName::new(&longest).unwrap();
    assert_eq!(
        serde_json::from_str::<ThemeName>(&serde_json::to_string(&saved).unwrap()).unwrap(),
        saved
    );
    let name = reference("test-assets", "paper").unwrap();
    assert_eq!(split_reference(&name), Some(("test-assets", "paper")));
    assert!(ThemeName::new(&name).is_ok());
    let mut theme = Theme::original();
    theme.name = name;
    assert!(theme.validate().is_ok());
    assert!(Theme::parse(&serde_json::to_string(&theme).unwrap()).is_err());
    for name in [
        "repository:a:bad:name",
        "repository:../a:paper",
        "repository:a:Paper",
        "repository:seeddesk:paper",
    ] {
        assert!(split_reference(name).is_none());
        assert!(ThemeName::new(name).is_err());
    }
    assert!(ThemeName::new(&"x".repeat(MAX_REFERENCE_BYTES + 1)).is_err());
}

#[test]
fn catalogue_documents_refuse_foreign_duplicate_or_invalid_entries() {
    let good = installed(vec![entry("test-assets", "original")]);
    assert_eq!(
        RepositoryThemes::read(&good.to_bytes().unwrap()).unwrap(),
        good
    );
    for corrupt in [
        |doc: &mut RepositoryThemes| doc.themes.push(doc.themes[0].clone()),
        |doc| doc.themes[0].commit = "A".repeat(40),
        |doc| doc.themes[0].theme.name = "other".into(),
        |doc| doc.schema += 1,
    ] as [fn(&mut RepositoryThemes); 4]
    {
        let mut bad = good.clone();
        corrupt(&mut bad);
        assert!(bad.to_bytes().is_err());
    }
    let bad = installed(vec![entry("test-assets", "paper"); MAX_THEMES + 1]);
    assert!(bad.to_bytes().is_err());
    let written = serde_json::to_vec(&bad).unwrap();
    assert_err_contains(RepositoryThemes::read(&written), &["too many entries"]);
    assert!(RepositoryThemes::read(&vec![b' '; MAX_CATALOGUE_BYTES + 1]).is_err());
}

#[test]
fn overlays_replace_only_qualified_entries_and_keep_original_and_other_repositories() {
    let base = installed(vec![
        entry("one", "paper"),
        entry("two", "paper"),
        entry("one", "original"),
    ]);
    let mut replacement = entry("one", "paper");
    replacement.theme.label = "Preview".into();
    let overlay = preview(
        vec![replacement],
        vec![reference("one", "original").unwrap()],
    );
    assert_eq!(
        ThemePreview::read(&overlay.to_bytes().unwrap()).unwrap(),
        overlay
    );
    let combined = AvailableThemes::of(&base, Some(&overlay));
    assert_eq!(
        combined.resolve("repository:one:paper").unwrap().label,
        "Preview"
    );
    assert!(combined.contains("repository:two:paper"));
    assert!(!combined.contains("repository:one:original"));
    assert_eq!(combined.resolve("original").unwrap(), Theme::original());
    assert_eq!(
        combined.resolve("repository:two:paper").unwrap().name,
        "repository:two:paper"
    );
    assert!(preview(Vec::new(), vec!["original".into()])
        .to_bytes()
        .is_err());
    assert!(preview(
        vec![entry("one", "paper")],
        vec![reference("one", "paper").unwrap()]
    )
    .to_bytes()
    .is_err());
}

/// Tests that validate_theme checks names and high-contrast readability, leaves ordinary contrast
/// and distinct-colour spacing to the theme, and rejects legacy accessibility_opt_outs as an
/// unknown field.
#[test]
fn shared_source_validation_checks_names_and_reading_with_high_contrast() {
    for shipped in SHIPPED {
        let parsed = Theme::parse(shipped.file).unwrap();
        if parsed
            .bundle
            .as_ref()
            .is_some_and(super::super::ThemeBundleSpec::claims_built_in_wasm)
        {
            let refusal = validate_theme(shipped.name, shipped.file).unwrap_err();
            assert!(
                refusal.contains("built into SeedDesk"),
                "{}: {refusal}",
                shipped.name
            );
            let mut repo_form = parsed;
            repo_form.bundle.as_mut().unwrap().wasm = None;
            validate_theme(shipped.name, &serde_json::to_string(&repo_form).unwrap()).unwrap();
        } else {
            validate_theme(shipped.name, shipped.file).unwrap();
        }
    }
    let mut sample = Theme::original();
    sample.name = "sample".into();
    let write = |theme: &Theme| serde_json::to_string(theme).unwrap();
    let mut theme = sample.clone();
    theme.label = "x".repeat(257);
    assert!(validate_theme("sample", &write(&theme)).is_err());
    assert!(validate_theme("other", &write(&sample)).is_err());
    validate_theme("sample", &write(&sample)).unwrap();

    // Heavy scanlines take ordinary pairs below WCAG 2 AA; high contrast
    // draws no screen effect, so it still reads.
    let mut faint = sample.clone();
    faint.effect = Some(
        serde_json::from_value(serde_json::json!([{
            "name": "scanlines",
            "parameters": { "strength": 0.5, "period": 3, "speed": 0 }
        }]))
        .unwrap(),
    );
    let resolved = faint.clone().resolved(Accent::ORIGINAL);
    assert!(!readability::shortfalls(&resolved, false).is_empty());
    assert!(readability::shortfalls(&resolved, true).is_empty());
    validate_theme("sample", &write(&faint)).unwrap();

    let mut close = sample.clone();
    close.palette.shell.status.warning = close.palette.shell.status.error;
    assert!(
        !readability::indistinct_statuses(&close.clone().resolved(Accent::ORIGINAL)).is_empty()
    );
    validate_theme("sample", &write(&close)).unwrap();

    // The pointer keeps its own colours under high contrast, so an outline
    // drawn in the pointer's fill is something high contrast cannot mend.
    let mut lost = sample.clone();
    lost.palette.shell.pointer_outline = lost.palette.shell.pointer_fill;
    assert_err_contains(
        validate_theme("sample", &write(&lost)),
        &["(high contrast)"],
    );

    let mut written: serde_json::Value = serde_json::to_value(&sample).unwrap();
    written["accessibility_opt_outs"] = serde_json::json!({ "contrast": true });
    assert_err_contains(
        validate_theme("sample", &written.to_string()),
        &["accessibility_opt_outs"],
    );
}

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "seeddesk-catalogue-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(catalogue_path(&path).parent().unwrap()).unwrap();
        Self(path)
    }
    /// Lists `names` as the person's asset repositories, as Settings does.
    fn list(&self, names: &[&str]) {
        let repositories = names
            .iter()
            .map(|name| {
                format!(
                    r#"{{"name": "{name}", "url": "https://example.invalid/{name}.git", "trust": "co_dev"}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.write_list(&format!(
            r#"{{"schema": 2, "repositories": [{repositories}]}}"#
        ));
    }
    fn write_list(&self, text: &str) {
        let path = repository_list_path(&self.0);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, text).unwrap();
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_permission_request_needs_a_complete_declaration_and_digest() {
    let mut theme = entry("one", "paper");
    let legacy = installed(vec![theme.clone()]).to_bytes().unwrap();
    assert!(RepositoryThemes::read(&legacy).unwrap().themes[0]
        .request
        .is_none());
    theme.request = Some(RequestedAccess {
        source_sha256: "3".repeat(64),
        read_screen: true,
        run_module: false,
        draw_overlay: false,
        read_pointer: false,
        react_to_windows: false,
        deform_windows: false,
        link_controls: false,
    });
    let valid = installed(vec![theme]);
    assert_eq!(
        RepositoryThemes::read(&valid.to_bytes().unwrap()).unwrap(),
        valid
    );
    for (key, value) in [
        ("unknown", serde_json::json!(true)),
        ("link_controls", serde_json::json!(1)),
        ("read_screen", serde_json::json!(false)),
        ("run_module", serde_json::json!(1)),
        ("source_sha256", serde_json::json!("a".repeat(63))),
        ("source_sha256", serde_json::json!("G".repeat(64))),
    ] {
        let mut document = serde_json::to_value(&valid).unwrap();
        document["themes"][0]["request"][key] = value;
        assert!(
            RepositoryThemes::read(&serde_json::to_vec(&document).unwrap()).is_err(),
            "{key}"
        );
    }
    let serialized = serde_json::to_string(&valid).unwrap();
    assert!(!serialized.contains("react_to_windows"));
    for key in ["react_to_windows", "deform_windows", "link_controls"] {
        let mut document = serde_json::to_value(&valid).unwrap();
        let request = &mut document["themes"][0]["request"];
        request["read_screen"] = false.into();
        request[key] = true.into();
        let decoded = RepositoryThemes::read(&serde_json::to_vec(&document).unwrap()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), document);
    }
    let repeated = serialized.replacen(
        r#""read_screen":true"#,
        r#""read_screen":true,"read_screen":true"#,
        1,
    );
    assert!(RepositoryThemes::read(repeated.as_bytes()).is_err());
}

#[test]
fn permission_requests_follow_the_preview_owner_and_disappear_on_read_errors() {
    let home = Home::new();
    home.list(&["one"]);
    let mut cache = CatalogueCache::new(home.0.clone());
    let mut theme = entry("one", "paper");
    let request = RequestedAccess {
        source_sha256: "4".repeat(64),
        read_screen: false,
        run_module: false,
        draw_overlay: true,
        read_pointer: false,
        react_to_windows: false,
        deform_windows: false,
        link_controls: false,
    };
    theme.request = Some(request.clone());
    let base = installed(vec![theme.clone()]).to_bytes().unwrap();
    let catalogue = catalogue_path(&home.0);
    let overlay = preview_path(&home.0);
    seeddesk_atomic_file::write(&catalogue, &base).unwrap();
    let active = |cache: &CatalogueCache| {
        cache
            .snapshot()
            .find("repository:one:paper")
            .unwrap()
            .clone()
    };
    assert!(cache.refresh());
    assert_eq!(active(&cache).request.as_ref(), Some(&request));
    assert!(active(&cache).preview_owner.is_none());
    let mut delta = preview(vec![theme], vec![]);
    for owner in ["a".repeat(32), "b".repeat(32)] {
        delta.owner.clone_from(&owner);
        seeddesk_atomic_file::write(&overlay, delta.to_bytes().unwrap()).unwrap();
        assert!(cache.refresh());
        assert_eq!(active(&cache).preview_owner.as_ref(), Some(&owner));
        assert_eq!(active(&cache).request.as_ref(), Some(&request));
    }
    for (path, good) in [(&catalogue, base), (&overlay, delta.to_bytes().unwrap())] {
        seeddesk_atomic_file::write(path, b"damaged").unwrap();
        assert!(cache.refresh());
        assert!(cache.error().is_some());
        assert!(active(&cache).request.is_none());
        assert!(!cache.refresh());
        seeddesk_atomic_file::write(path, good).unwrap();
        assert!(cache.refresh());
        assert!(cache.error().is_none());
        assert_eq!(active(&cache).request.as_ref(), Some(&request));
    }
    home.write_list("damaged");
    assert!(cache.refresh());
    assert!(active(&cache).request.is_none());
    home.list(&["one"]);
    assert!(cache.refresh());
    assert_eq!(active(&cache).request.as_ref(), Some(&request));
    std::fs::remove_file(overlay).unwrap();
    assert!(cache.refresh());
    assert!(active(&cache).preview_owner.is_none());
}

#[test]
fn cache_adopts_whole_updates_retains_malformed_data_and_notices_removal() {
    let home = Home::new();
    home.list(&["one"]);
    let mut cache = CatalogueCache::new(home.0.clone());
    assert!(!cache.refresh());
    let base = installed(vec![entry("one", "paper")]);
    seeddesk_atomic_file::write(catalogue_path(&home.0), base.to_bytes().unwrap()).unwrap();
    assert!(cache.refresh());
    let snapshot = cache.snapshot();
    let work = cache.work;
    assert!(!cache.refresh());
    assert_eq!(
        cache.work, work,
        "unchanged files do no parsing or composition"
    );
    assert!(Arc::ptr_eq(&snapshot, &cache.snapshot()));
    seeddesk_atomic_file::write(catalogue_path(&home.0), b"damaged").unwrap();
    assert!(!cache.refresh());
    assert!(cache.error().is_some());
    let work = cache.work;
    assert!(!cache.refresh());
    assert_eq!(
        cache.work, work,
        "unchanged malformed files do no parsing or composition"
    );
    assert!(
        cache.error().is_some(),
        "the refusal is retained with its observation"
    );
    assert!(Arc::ptr_eq(&snapshot, &cache.snapshot()));
    let overlay = preview(Vec::new(), vec![reference("one", "paper").unwrap()]);
    seeddesk_atomic_file::write(preview_path(&home.0), overlay.to_bytes().unwrap()).unwrap();
    assert!(cache.refresh());
    assert!(!cache.snapshot().contains("repository:one:paper"));
    std::fs::remove_file(preview_path(&home.0)).unwrap();
    assert!(cache.refresh());
    assert!(cache.snapshot().contains("repository:one:paper"));
    std::fs::remove_file(catalogue_path(&home.0)).unwrap();
    assert!(cache.refresh());
    assert!(!cache.snapshot().contains("repository:one:paper"));
    assert!(cache.snapshot().contains("original"));
}

/// Tests format 1 (no trust) and format 2 (per-repo trust) list parsing: unreadable lists withhold
/// nothing, and external repos require an approved commit.
#[test]
fn the_repository_list_is_read_in_both_formats_and_refused_otherwise() {
    let home = Home::new();
    let path = repository_list_path(&home.0);
    let names = |names: &[&str]| Some(names.iter().map(|name| name.to_string()).collect());
    assert_eq!(read_listed_repositories(&path), names(&[]), "no list");
    for (text, expected) in [
        (
            r#"{"schema": 1, "repositories": [
                {"name": "one", "url": "https://example.invalid/one.git"},
                {"name": "two", "url": "https://example.invalid/two.git", "branch": "stable"}
            ]}"#,
            names(&["one", "two"]),
        ),
        (
            r#"{"schema": 2, "repositories": [
                {"name": "one", "url": "https://example.invalid/one.git", "trust": "co_dev"},
                {"name": "two", "url": "https://example.invalid/two.git", "branch": "stable",
                 "trust": "external", "approved_commit": "0123456789abcdef0123456789abcdef01234567"},
                {"name": "three", "url": "https://example.invalid/three.git", "trust": "external"},
                {"name": "four", "url": "https://example.invalid/four.git", "trust": "external",
                 "approved_commit": null},
                {"name": "five", "url": "https://example.invalid/five.git", "trust": "external",
                 "approved_commit": "0123456789"},
                {"name": "six", "url": "https://example.invalid/six.git", "trust": "external",
                 "approved_commit": 6}
            ]}"#,
            names(&["one", "two"]),
        ),
        (
            r#"{"schema": 2, "repositories": [
                {"name": "one", "url": "https://example.invalid/one.git"}
            ]}"#,
            None,
        ),
        (
            r#"{"schema": 2, "repositories": [
                {"name": "one", "url": "https://example.invalid/one.git", "trust": "maybe"}
            ]}"#,
            None,
        ),
        (
            r#"{"schema": 2, "repositories": [
                {"name": "one", "url": "https://example.invalid/one.git", "trust": "co_dev", "more": 1}
            ]}"#,
            None,
        ),
        (
            r#"{"schema": 1, "repositories": [
                {"name": "one", "url": "https://example.invalid/one.git", "trust": "co_dev"}
            ]}"#,
            None,
        ),
        (r#"{"schema": 3, "repositories": []}"#, None),
        (r#"{"schema": 0, "repositories": []}"#, None),
    ] {
        home.write_list(text);
        assert_eq!(read_listed_repositories(&path), expected, "{text}");
    }
}

/// Tests immediate filtering when a repo is unlisted (before Mutator updates the catalogue) and
/// restoration on re-add, plus that an unreadable list removes nothing while a missing list offers
/// nothing.
#[test]
fn themes_of_a_repository_no_longer_listed_are_not_offered() {
    let home = Home::new();
    home.list(&["one", "two"]);
    let catalogue = installed(vec![entry("one", "paper"), entry("two", "slate")]);
    seeddesk_atomic_file::write(catalogue_path(&home.0), catalogue.to_bytes().unwrap()).unwrap();
    let mut cache = CatalogueCache::new(home.0.clone());
    assert!(cache.refresh());
    assert!(cache.snapshot().contains("repository:one:paper"));
    assert!(cache.snapshot().contains("repository:two:slate"));

    home.list(&["one"]);
    assert!(
        cache.refresh(),
        "removing a repository changes what is offered"
    );
    assert!(cache.snapshot().contains("repository:one:paper"));
    assert!(!cache.snapshot().contains("repository:two:slate"));
    assert_eq!(
        cache.installed(),
        &catalogue,
        "the catalogue itself still holds what the Mutator has not removed yet"
    );
    assert!(cache.error().is_none(), "a removal is no failure");

    home.write_list("not a list");
    assert!(cache.refresh(), "an unreadable list withholds nothing");
    assert!(cache.snapshot().contains("repository:two:slate"));

    std::fs::remove_file(repository_list_path(&home.0)).unwrap();
    assert!(cache.refresh(), "no list lists no repository");
    assert!(!cache.snapshot().contains("repository:one:paper"));
    assert!(cache.snapshot().contains("original"));

    home.list(&["one", "two"]);
    assert!(cache.refresh());
    assert!(cache.snapshot().contains("repository:two:slate"));
}

/// An external repository's installed themes are offered only while the
/// list names an approved commit for it: added again after being removed,
/// it names none, and its themes stay hidden until the person approves one.
#[test]
fn themes_of_an_external_repository_without_an_approved_commit_are_not_offered() {
    let home = Home::new();
    let external = |approved: Option<&str>| {
        let approved = approved.map_or("null".to_owned(), |commit| format!("\"{commit}\""));
        format!(
            r#"{{"schema": 2, "repositories": [{{"name": "one", "url": "https://example.invalid/one.git", "trust": "external", "approved_commit": {approved}}}]}}"#
        )
    };
    home.write_list(&external(Some("0123456789abcdef0123456789abcdef01234567")));
    let catalogue = installed(vec![entry("one", "paper")]);
    seeddesk_atomic_file::write(catalogue_path(&home.0), catalogue.to_bytes().unwrap()).unwrap();
    let mut cache = CatalogueCache::new(home.0.clone());
    assert!(cache.refresh());
    assert!(cache.snapshot().contains("repository:one:paper"));

    home.write_list(&external(None));
    assert!(
        cache.refresh(),
        "no approved commit changes what is offered"
    );
    assert!(!cache.snapshot().contains("repository:one:paper"));
    assert_eq!(cache.installed(), &catalogue);

    home.write_list(&external(Some("89abcdef0123456789abcdef0123456789abcdef")));
    assert!(cache.refresh());
    assert!(cache.snapshot().contains("repository:one:paper"));
}

#[test]
fn runtime_publication_resolves_qualified_theme_and_recovers_without_changing_selection() {
    let previous = available();
    let preferences = crate::appearance::Preferences {
        theme: ThemeName::new("repository:one:paper").unwrap(),
        ..Default::default()
    };
    let themes = installed(vec![entry("one", "paper")]);
    adopt_available(Arc::new(AvailableThemes::of(&themes, None)));
    let published = Published::of(&preferences);
    assert!(published.describes(&preferences));
    assert_eq!(
        Published::read(&published.to_bytes().unwrap()).unwrap(),
        published
    );
    adopt_available(Arc::new(AvailableThemes::default()));
    assert_eq!(Published::of(&preferences).theme.name, "original");
    assert_eq!(preferences.theme.as_str(), "repository:one:paper");
    adopt_available(previous);
}

#[test]
fn publication_retries_a_refusal_without_reparsing_and_skips_successful_unchanged_data() {
    let mut publication = Publication::default();
    let snapshot = Arc::new(AvailableThemes::default());
    let mut calls = 0;
    let mut update = |_| {
        calls += 1;
        if calls == 1 {
            Err("writer occupied".into())
        } else {
            Ok(())
        }
    };
    assert!(publication.update(&snapshot, &mut update).is_err());
    assert!(publication.update(&snapshot, &mut update).is_ok());
    assert!(publication.update(&snapshot, &mut update).is_ok());
    assert_eq!(
        calls, 2,
        "successful unchanged data publishes once; a refusal remains pending"
    );
}

#[test]
fn inactive_publication_neither_calls_nor_memoizes_until_activation_publishes_unchanged_data() {
    let mut publication = Publication::default();
    let snapshot = Arc::new(AvailableThemes::default());
    let mut calls = 0;
    let mut update = |_| {
        calls += 1;
        Ok(())
    };
    assert_eq!(publication.observe(false, &snapshot, &mut update), None);
    assert_eq!(publication.observe(false, &snapshot, &mut update), None);
    assert!(
        publication.last.is_none(),
        "an inactive pass memoizes nothing"
    );
    assert_eq!(publication.observe(true, &snapshot, &mut update), None);
    assert_eq!(publication.observe(true, &snapshot, &mut update), None);
    assert_eq!(
        calls, 1,
        "activation publishes the unchanged snapshot exactly once"
    );
}

#[test]
fn activated_publication_retries_a_failed_write_on_the_next_pass() {
    let mut publication = Publication::default();
    let snapshot = Arc::new(AvailableThemes::default());
    let mut calls = 0;
    let mut update = |_| {
        calls += 1;
        if calls == 1 {
            Err("writer occupied".to_owned())
        } else {
            Ok(())
        }
    };
    assert_eq!(publication.observe(false, &snapshot, &mut update), None);
    assert_eq!(
        publication.observe(true, &snapshot, &mut update),
        Some("writer occupied".to_owned())
    );
    assert_eq!(publication.observe(true, &snapshot, &mut update), None);
    assert_eq!(publication.observe(true, &snapshot, &mut update), None);
    assert_eq!(calls, 2, "a refusal stays pending until one write succeeds");
}

#[test]
fn reader_wait_ends_on_activation_or_stop_and_activations_coalesce() {
    let mut control = Control::default();
    assert!(
        control.keep_waiting(false),
        "an idle inactive reader sleeps"
    );
    assert!(
        control.activate(),
        "the first activation changes the reader"
    );
    assert!(!control.activate(), "a repeated activation coalesces");
    assert!(
        !control.keep_waiting(false),
        "a reader that last saw inactive notices activation"
    );
    assert!(
        control.keep_waiting(true),
        "an active reader sleeps to its tick"
    );
    control.stop = true;
    assert!(!control.keep_waiting(true));
    assert!(!control.keep_waiting(false));
}

#[test]
fn activating_an_inactive_client_publishes_through_its_reader() {
    let home = Home::new();
    let (sender, published) = std::sync::mpsc::channel();
    let client = CatalogueClient::new_with_inactive_update(home.0.clone(), move |snapshot| {
        let _ = sender.send(snapshot);
        Ok(())
    })
    .unwrap();
    client.activate_updates();
    client.activate_updates();
    let snapshot = published.recv().unwrap();
    assert!(Arc::ptr_eq(&snapshot, &client.snapshot()));
}

#[test]
fn generic_update_client_publishes_without_activation() {
    let home = Home::new();
    let (sender, published) = std::sync::mpsc::channel();
    let client = CatalogueClient::new_with_update(home.0.clone(), move |snapshot| {
        let _ = sender.send(snapshot);
        Ok(())
    })
    .unwrap();
    let snapshot = published.recv().unwrap();
    assert!(Arc::ptr_eq(&snapshot, &client.snapshot()));
}

#[test]
fn catalogues_and_previews_refuse_each_nonpositive_metric() {
    let good = entry("test-assets", "good");
    let mut catalogue = installed(vec![good.clone()]);
    for (id, field) in [("start", 0), ("detail", 1), ("widgets", 2)] {
        let mut bad = entry("test-assets", id);
        match field {
            0 => bad.theme.spacing.shell.start_row_height = 0,
            1 => bad.theme.typography.shell.detail.line_height = -1,
            _ => bad.theme.spacing.widgets.shared_row_height = 0,
        }
        assert!(installed(vec![bad.clone()]).to_bytes().is_err());
        let preview = preview(vec![bad.clone()], vec![]);
        assert!(preview.to_bytes().is_err());
        assert!(ThemePreview::read(&serde_json::to_vec(&preview).unwrap()).is_err());
        catalogue.themes.push(bad);
    }
    let bytes = serde_json::to_vec(&catalogue).unwrap();
    assert!(RepositoryThemes::read(&bytes).is_err());
}
