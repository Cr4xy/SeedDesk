use super::*;
use std::collections::BTreeMap;

fn program(id: &str, claims: bool, takes_file: bool) -> Program {
    Program {
        kind: ProgramKind::Entry,
        program: id.to_owned(),
        name: id.to_owned(),
        detail: String::new(),
        claims,
        takes_file,
        default: false,
    }
}

#[derive(Default)]
struct FixtureCatalog {
    by_type: BTreeMap<String, Vec<Program>>,
    missing: Vec<String>,
    unsupported: Vec<String>,
}

impl Catalog for FixtureCatalog {
    fn types(&mut self) -> Result<TypeList, String> {
        Ok(TypeList {
            types: self.by_type.keys().cloned().collect(),
            omitted: 0,
        })
    }
    fn programs(&mut self, kind: &str, default: Option<&str>) -> Result<TypePrograms, String> {
        Ok(TypePrograms {
            programs: self.by_type.get(kind).cloned().unwrap_or_default(),
            omitted: 0,
            default_status: default.map(|id| {
                if self.missing.iter().any(|missing| missing == id) {
                    DefaultStatus::Missing
                } else if self.unsupported.iter().any(|unsupported| unsupported == id) {
                    DefaultStatus::Unsupported
                } else {
                    DefaultStatus::Available
                }
            }),
        })
    }
}

fn preferences(directory: &crate::test_support::Directory) -> Preferences {
    let shared_path = directory.path.join("mimeapps.list");
    Preferences {
        sources: vec![Source {
            path: shared_path.clone(),
            scope: associations::Scope::User,
        }],
        shared_path,
    }
}

#[test]
fn browser_choice_groups_both_schemes_and_never_html() {
    let root = crate::test_support::Directory::new("default-browser");
    let prefs = preferences(&root);
    seeddesk_atomic_file::write(
        &prefs.shared_path,
        "[Default Applications]\ntext/html=html-editor.desktop;\n",
    )
    .unwrap();
    let mut catalog = FixtureCatalog::default();
    catalog.by_type.insert(
        associations::scheme_type("http"),
        vec![
            program("complete", true, true),
            program("http-only", true, true),
        ],
    );
    catalog.by_type.insert(
        associations::scheme_type("https"),
        vec![program("complete", true, true)],
    );
    let initial = snapshot(&prefs, &mut catalog, None).unwrap();
    assert_eq!(
        initial
            .browser
            .candidates
            .iter()
            .map(|row| row.program.as_str())
            .collect::<Vec<_>>(),
        ["complete"]
    );
    let update = perform(
        1,
        Command::Choose {
            selection: Selection::Browser,
            association_id: "complete.desktop".to_owned(),
        },
        &prefs,
        &mut catalog,
    );
    assert_eq!(update.saved, Some(Ok(())));
    let result = update.snapshot.unwrap();
    assert_eq!(result.browser.common_default(), Some("complete.desktop"));
    assert!(result.browser.can_reset);
    assert_eq!(
        associations::Snapshot::of(&prefs.sources)
            .resolve("text/html")
            .effective
            .as_deref(),
        Some("html-editor.desktop")
    );
    assert_eq!(
        Selection::Type("X-SCHEME-HANDLER/HTTPS".to_owned())
            .association_types()
            .unwrap(),
        vec![associations::scheme_type("https")]
    );
    assert!(prefs
        .choose(&Selection::Browser, "http-only.desktop", &mut catalog)
        .is_err());
}

#[test]
fn selected_missing_and_inherited_unsupported_handlers_remain_visible() {
    let root = crate::test_support::Directory::new("default-missing");
    let mut prefs = preferences(&root);
    let system = root.path.join("system.list");
    prefs.sources.push(Source {
        path: system.clone(),
        scope: associations::Scope::System,
    });
    seeddesk_atomic_file::write(
        &prefs.shared_path,
        "[Default Applications]\nx-scheme-handler/http=gone.desktop;\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        &system,
        "[Default Applications]\nx-scheme-handler/https=file-only.desktop;\n",
    )
    .unwrap();
    let mut catalog = FixtureCatalog {
        missing: vec!["gone.desktop".into()],
        unsupported: vec!["file-only.desktop".into()],
        ..FixtureCatalog::default()
    };
    for scheme in ["http", "https"] {
        catalog.by_type.insert(
            associations::scheme_type(scheme),
            vec![program("available", true, true)],
        );
    }
    let result = snapshot(&prefs, &mut catalog, None).unwrap();
    let http = &result.browser.types[0];
    let https = &result.browser.types[1];
    assert_eq!(http.resolution.effective.as_deref(), Some("gone.desktop"));
    assert_eq!(http.default_status, Some(DefaultStatus::Missing));
    assert!(http.resolution.is_user_override());
    assert_eq!(https.default_status, Some(DefaultStatus::Unsupported));
    assert_eq!(
        https.resolution.origin.as_ref().unwrap().scope,
        associations::Scope::System
    );
    assert_eq!(result.browser.common_default(), None);
    assert!(result.types.contains(&associations::scheme_type("http")));
}

#[test]
fn stale_or_malformed_choices_are_refused_without_writing() {
    let root = crate::test_support::Directory::new("default-stale");
    let prefs = preferences(&root);
    seeddesk_atomic_file::write(&prefs.shared_path, "# unchanged\n").unwrap();
    let mut catalog = FixtureCatalog::default();
    catalog
        .by_type
        .insert("text/plain".into(), vec![program("editor", true, true)]);
    let stale = snapshot(
        &prefs,
        &mut catalog,
        Some(Selection::Type("text/plain".into())),
    )
    .unwrap();
    let selected = stale.inspected.unwrap().candidates[0]
        .association_id()
        .unwrap();
    catalog.by_type.clear();
    assert!(prefs
        .choose(
            &Selection::Type("text/plain".into()),
            &selected,
            &mut catalog
        )
        .is_err());
    for id in [
        "",
        "editor",
        ".desktop",
        "../editor.desktop",
        "editor.desktop\n",
        "a/b.desktop",
    ] {
        assert!(
            prefs
                .choose(&Selection::Type("text/plain".into()), id, &mut catalog)
                .is_err(),
            "{id}"
        );
    }
    for kind in [
        "",
        "text",
        "text/plain=other",
        "x-scheme-handler/1bad",
        "X-SCHEME-HANDLER/bad scheme",
    ] {
        assert!(
            Selection::Type(kind.into()).association_types().is_err(),
            "{kind}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&prefs.shared_path).unwrap(),
        "# unchanged\n"
    );
}

#[test]
fn unsupported_candidates_cannot_be_saved_as_defaults() {
    let root = crate::test_support::Directory::new("default-unsupported");
    let prefs = preferences(&root);
    let mut catalog = FixtureCatalog::default();
    let mut app = program("native-browser", true, true);
    app.kind = ProgramKind::App;
    let mut desktop = program("shell", true, true);
    desktop.kind = ProgramKind::Desktop;
    for scheme in ["http", "https"] {
        catalog.by_type.insert(
            associations::scheme_type(scheme),
            vec![
                program("file-only", true, false),
                program("unclaimed", false, true),
                app.clone(),
                desktop.clone(),
            ],
        );
    }
    assert!(snapshot(&prefs, &mut catalog, None)
        .unwrap()
        .browser
        .candidates
        .is_empty());
    for id in [
        "file-only.desktop",
        "unclaimed.desktop",
        "seeddesk-native-browser.desktop",
        "shell.desktop",
    ] {
        assert!(prefs.choose(&Selection::Browser, id, &mut catalog).is_err());
    }
    assert!(!prefs.shared_path.exists());
}

#[test]
fn fresh_edits_preserve_changes_made_after_a_snapshot() {
    let root = crate::test_support::Directory::new("default-concurrent");
    let prefs = preferences(&root);
    seeddesk_atomic_file::write(
        &prefs.shared_path,
        "[Default Applications]\ntext/plain=old.desktop;\n",
    )
    .unwrap();
    let mut catalog = FixtureCatalog::default();
    catalog
        .by_type
        .insert("text/plain".into(), vec![program("editor", true, true)]);
    let _stale = snapshot(&prefs, &mut catalog, None).unwrap();
    seeddesk_atomic_file::write(&prefs.shared_path, "# external edit\n[Default Applications]\ntext/plain=old.desktop;\naudio/mpeg=player.desktop;\n[Unrelated]\nkeep=value\n").unwrap();
    assert!(prefs
        .choose(
            &Selection::Type("text/plain".into()),
            "editor.desktop",
            &mut catalog
        )
        .is_ok());
    let saved = std::fs::read_to_string(&prefs.shared_path).unwrap();
    assert!(saved.contains("# external edit"));
    assert!(saved.contains("audio/mpeg=player.desktop;"));
    assert!(saved.contains("keep=value"));
    assert!(saved.contains("text/plain=editor.desktop;"));
}

#[test]
fn reset_clears_each_user_scope_and_preserves_inherited_and_unrelated_defaults() {
    let root = crate::test_support::Directory::new("default-reset");
    let mut prefs = preferences(&root);
    let specific = root.path.join("seeddesk.list");
    let legacy = root.path.join("legacy.list");
    let system = root.path.join("system.list");
    prefs.sources.insert(
        0,
        Source {
            path: specific.clone(),
            scope: associations::Scope::UserDesktop,
        },
    );
    prefs.sources.push(Source {
        path: legacy.clone(),
        scope: associations::Scope::UserLegacy,
    });
    prefs.sources.push(Source {
        path: system.clone(),
        scope: associations::Scope::System,
    });
    for path in [&specific, &prefs.shared_path, &legacy] {
        seeddesk_atomic_file::write(path, "[Default Applications]\nx-scheme-handler/mailto=user.desktop;\ntext/plain=editor.desktop;\n[Added Associations]\nx-scheme-handler/mailto=known.desktop;\n").unwrap();
    }
    seeddesk_atomic_file::write(
        &system,
        "[Default Applications]\nx-scheme-handler/mailto=inherited.desktop;\n",
    )
    .unwrap();
    prefs.reset(&Selection::Mailer).unwrap();
    let fresh =
        associations::Snapshot::of(&prefs.sources).resolve(&associations::scheme_type("mailto"));
    assert_eq!(fresh.user_choice, None);
    assert_eq!(fresh.effective.as_deref(), Some("inherited.desktop"));
    for path in [&specific, &prefs.shared_path, &legacy] {
        let saved = std::fs::read_to_string(path).unwrap();
        assert!(saved.contains("text/plain=editor.desktop;"));
        assert!(saved.contains("mailto=known.desktop;"));
        assert!(!saved.contains("mailto=user.desktop;"));
    }
}

#[test]
fn worker_commands_report_the_save_and_actual_readback_separately() {
    let root = crate::test_support::Directory::new("default-command");
    let prefs = preferences(&root);
    let mut catalog = FixtureCatalog::default();
    catalog.by_type.insert(
        "inode/directory".into(),
        vec![program("folders", true, true)],
    );
    let chosen = perform(
        55,
        Command::Choose {
            selection: Selection::FileManager,
            association_id: "folders.desktop".into(),
        },
        &prefs,
        &mut catalog,
    );
    assert_eq!(chosen.request, 55);
    assert_eq!(chosen.saved, Some(Ok(())));
    assert_eq!(
        chosen.snapshot.unwrap().file_manager.common_default(),
        Some("folders.desktop")
    );
    let reset = perform(
        56,
        Command::Reset {
            selection: Selection::FileManager,
        },
        &prefs,
        &mut catalog,
    );
    assert_eq!(reset.saved, Some(Ok(())));
    assert_eq!(reset.snapshot.unwrap().file_manager.common_default(), None);
}

#[test]
fn query_wire_has_no_path_uri_or_launch_operation() {
    let body = serde_json::to_value(Request::ListType {
        service: SERVICE,
        version: VERSION,
        mime_type: "text/plain",
        default: Some("viewer.desktop"),
    })
    .unwrap();
    assert_eq!(body["operation"], "list_type");
    assert!(body.get("path").is_none() && body.get("uri").is_none());
    let reply: Reply = serde_json::from_value(serde_json::json!({
        "result":"programs", "version":1, "programs":[], "omitted":0, "default_status":"missing"
    }))
    .unwrap();
    assert!(matches!(
        reply,
        Reply::Programs {
            version: VERSION,
            default_status: Some(DefaultStatus::Missing),
            ..
        }
    ));
}

#[test]
fn an_exact_scheme_edit_preserves_the_other_scheme_and_html() {
    let root = crate::test_support::Directory::new("default-exact-scheme");
    let prefs = preferences(&root);
    seeddesk_atomic_file::write(&prefs.shared_path, "[Default Applications]\nx-scheme-handler/http=old.desktop;\nx-scheme-handler/https=old.desktop;\ntext/html=editor.desktop;\n").unwrap();
    let mut catalog = FixtureCatalog::default();
    catalog.by_type.insert(
        associations::scheme_type("https"),
        vec![program("chosen", true, true)],
    );
    prefs
        .choose(
            &Selection::Type(associations::scheme_type("https")),
            "chosen.desktop",
            &mut catalog,
        )
        .unwrap();
    let reading = associations::Snapshot::of(&prefs.sources);
    assert_eq!(
        reading
            .resolve(&associations::scheme_type("https"))
            .effective
            .as_deref(),
        Some("chosen.desktop")
    );
    assert_eq!(
        reading
            .resolve(&associations::scheme_type("http"))
            .effective
            .as_deref(),
        Some("old.desktop")
    );
    assert_eq!(
        reading.resolve("text/html").effective.as_deref(),
        Some("editor.desktop")
    );
}

#[test]
fn a_saved_choice_is_removed_only_from_its_own_removal_statements() {
    let root = crate::test_support::Directory::new("default-unremove");
    let mut prefs = preferences(&root);
    let specific = root.path.join("specific.list");
    prefs.sources.insert(
        0,
        Source {
            path: specific.clone(),
            scope: associations::Scope::UserDesktop,
        },
    );
    let contents = "[Removed Associations]\ntext/plain=editor.desktop;other.desktop;\nimage/png=editor.desktop;\n";
    seeddesk_atomic_file::write(&specific, contents).unwrap();
    seeddesk_atomic_file::write(&prefs.shared_path, contents).unwrap();
    let mut catalog = FixtureCatalog::default();
    catalog
        .by_type
        .insert("text/plain".into(), vec![program("editor", true, true)]);
    prefs
        .choose(
            &Selection::Type("text/plain".into()),
            "editor.desktop",
            &mut catalog,
        )
        .unwrap();
    for path in [&specific, &prefs.shared_path] {
        let reading = associations::Snapshot::of(&[Source {
            path: path.to_path_buf(),
            scope: associations::Scope::User,
        }]);
        assert_eq!(reading.resolve("text/plain").removed, ["other.desktop"]);
        assert_eq!(reading.resolve("image/png").removed, ["editor.desktop"]);
    }
    let shared = associations::Snapshot::of(&prefs.sources).resolve("text/plain");
    assert_eq!(shared.effective.as_deref(), Some("editor.desktop"));
    assert!(shared.added.contains(&"editor.desktop".to_owned()));
}

#[test]
fn channel_admission_preserves_one_owned_request_and_never_repeats_a_save() {
    let (commands, queue) = mpsc::sync_channel(1);
    let (send, replies) = mpsc::channel();
    let mut backend = Backend {
        commands,
        replies,
        next: 1,
        pending: None,
        pending_save: false,
    };
    assert_eq!(backend.submit(Command::Refresh { selection: None }), Ok(1));
    assert!(backend.busy());
    assert!(backend
        .submit(Command::Reset {
            selection: Selection::Browser
        })
        .is_err());
    assert_eq!(
        queue.try_recv().unwrap(),
        (1, Command::Refresh { selection: None })
    );
    assert!(backend.poll().is_none());
    send.send(Update {
        request: 1,
        saved: None,
        snapshot: Err("fixture".into()),
    })
    .unwrap();
    assert_eq!(backend.poll().unwrap().request, 1);
    assert!(!backend.busy());
    assert_eq!(
        backend.submit(Command::Reset {
            selection: Selection::Browser
        }),
        Ok(2)
    );
    assert_eq!(
        queue.try_recv().unwrap(),
        (
            2,
            Command::Reset {
                selection: Selection::Browser
            }
        )
    );
    drop(send);
    let stopped = backend.poll().unwrap();
    assert!(stopped.saved.unwrap().is_err());
    assert!(!backend.busy());
    assert!(
        queue.try_recv().is_err(),
        "an unconfirmed save is never replayed"
    );
}

#[test]
fn repository_app_short_default_upgrades_to_full_row_and_other_repository_stays_missing() {
    let root = crate::test_support::Directory::new("default-repo-app");
    let prefs = preferences(&root);
    seeddesk_atomic_file::write(
        &prefs.shared_path,
        "[Default Applications]\n\
         image/png=seeddesk-paint.desktop;\n\
         image/jpeg=seeddesk-paint.other.desktop;\n\
         [Added Associations]\n\
         image/webp=seeddesk-paint.desktop;\n",
    )
    .unwrap();

    let mut repo_paint = program("paint.photos", false, true);
    repo_paint.kind = ProgramKind::App;
    repo_paint.name = "photos · Paint".to_owned();

    let mut catalog = FixtureCatalog {
        missing: vec!["seeddesk-paint.other.desktop".into()],
        ..FixtureCatalog::default()
    };
    catalog
        .by_type
        .insert("image/png".into(), vec![repo_paint.clone()]);
    catalog
        .by_type
        .insert("image/jpeg".into(), vec![repo_paint.clone()]);
    catalog
        .by_type
        .insert("image/webp".into(), vec![repo_paint.clone()]);

    // An older short default is upgraded to the offered row's full name so
    // plain equality in Settings selects it.
    let png = snapshot(
        &prefs,
        &mut catalog,
        Some(Selection::Type("image/png".into())),
    )
    .unwrap()
    .inspected
    .unwrap();
    assert_eq!(png.candidates.len(), 1);
    assert_eq!(
        png.types[0].resolution.effective.as_deref(),
        Some("seeddesk-paint.photos.desktop")
    );
    assert_eq!(
        png.types[0].resolution.user_choice.as_deref(),
        Some("seeddesk-paint.photos.desktop")
    );
    assert_eq!(png.types[0].default_status, Some(DefaultStatus::Available));
    assert!(png.default_records_short_name());

    // Choosing that shown row again records its full name, and then nothing
    // is left to record.
    let saved = perform(
        1,
        Command::Choose {
            selection: Selection::Type("image/png".into()),
            association_id: "seeddesk-paint.photos.desktop".to_owned(),
        },
        &prefs,
        &mut catalog,
    );
    assert_eq!(saved.saved, Some(Ok(())));
    let png = saved.snapshot.unwrap().inspected.unwrap();
    assert_eq!(png.common_default(), Some("seeddesk-paint.photos.desktop"));
    assert!(!png.default_records_short_name());
    assert_eq!(
        associations::Snapshot::of(&prefs.sources)
            .resolve("image/png")
            .effective
            .as_deref(),
        Some("seeddesk-paint.photos.desktop")
    );

    // A short name in [Added Associations] still qualifies the repository app as a candidate.
    let webp = snapshot(
        &prefs,
        &mut catalog,
        Some(Selection::Type("image/webp".into())),
    )
    .unwrap()
    .inspected
    .unwrap();
    assert_eq!(webp.candidates.len(), 1);
    assert_eq!(webp.candidates[0].program, "paint.photos");

    // Choosing the repository app writes the pair and confirms.
    let saved = perform(
        1,
        Command::Choose {
            selection: Selection::Type("image/webp".into()),
            association_id: "seeddesk-paint.photos.desktop".to_owned(),
        },
        &prefs,
        &mut catalog,
    );
    assert_eq!(saved.saved, Some(Ok(())));
    let webp_after = saved.snapshot.unwrap().inspected.unwrap();
    assert_eq!(
        webp_after.common_default(),
        Some("seeddesk-paint.photos.desktop")
    );

    // A default naming another repository stays Missing and is not matched to photos.
    let jpeg = snapshot(
        &prefs,
        &mut catalog,
        Some(Selection::Type("image/jpeg".into())),
    )
    .unwrap()
    .inspected
    .unwrap();
    assert_eq!(
        jpeg.types[0].resolution.effective.as_deref(),
        Some("seeddesk-paint.other.desktop")
    );
    assert_eq!(jpeg.types[0].default_status, Some(DefaultStatus::Missing));
}
