use super::*;

fn app(id: &str) -> RepositoryApplication {
    RepositoryApplication {
        id: id.into(),
        repository: None,
        title: "Fixture app".into(),
        description: String::new(),
        keywords: Vec::new(),
        locales: Default::default(),
        artifact: "fixture-app".into(),
        icon_png: Vec::new(),
        width: 640,
        height: 480,
        background: false,
        open_path: false,
        command_argv: false,
        xwayland: false,
        type_ahead: false,
        noninteractive: false,
        unlisted: false,
        open_types: Vec::new(),
        open_extensions: Vec::new(),
        places: Vec::new(),
        capabilities: Default::default(),
    }
}

fn principal() -> RegisteredPrincipalId {
    RegisteredPrincipalId::new("fixture-app").unwrap()
}

fn record(
    catalog: &[RepositoryApplication],
    environment: &BTreeMap<String, ApplicationValue>,
) -> ManagedStartupEntry {
    ManagedStartupEntry {
        principal: principal(),
        recipe: default_recipe_for_request(&principal(), catalog, environment, &[], false).unwrap(),
        enabled: true,
    }
}

fn resolved() -> ResolvedDefaultRecipe {
    let catalog = [app("fixture-app")];
    let environment = BTreeMap::new();
    resolve_default_recipe(&record(&catalog, &environment), &catalog, &environment).unwrap()
}

fn evidence(presence: Presence) -> Evidence {
    Evidence {
        presence,
        detail: "Fixture duplicate evidence".into(),
        detail_text: None,
    }
}

fn context(evidence: &Evidence) -> StartupDecisionContext<'_> {
    StartupDecisionContext {
        mode: StartupMode::Once,
        evidence,
        xdg_complete: true,
        xdg: &[],
        xdg_aliases: &[],
        target: None,
        attempts: &[],
    }
}

fn xdg(id: &str, command: &[&str], reason: Option<&str>) -> StartupEntry {
    StartupEntry {
        id: id.into(),
        name: "XDG fixture".into(),
        path: PathBuf::from("/xdg/autostart").join(id),
        command: command.iter().map(|word| (*word).into()).collect(),
        dbus_name: None,
        terminal: false,
        directory: None,
        reason: reason.map(str::to_owned),
        reason_text: None,
    }
}

fn hidden_xdg(id: &str) -> StartupEntry {
    xdg(id, &[], Some("Hidden by the selected XDG entry."))
}

fn xdg_choice(entry: &StartupEntry, mode: StartupMode) -> XdgStartupChoice<'_> {
    XdgStartupChoice { entry, mode }
}

fn fixture_target(recipe: &ResolvedDefaultRecipe) -> StartupEntry {
    recipe
        .observation_target(Some(Path::new("/registry/fixture-app")))
        .unwrap()
}

#[test]
fn only_normal_installed_catalog_apps_have_default_startup_recipes() {
    let env = BTreeMap::new();
    assert_eq!(
        default_recipe_for_request(&principal(), &[], &env, &[], false),
        Err(UnsupportedStartupRecipe::NotInstalled)
    );
    let app = app("fixture-app");
    for catalog in [
        vec![RepositoryApplication {
            noninteractive: true,
            ..app.clone()
        }],
        vec![RepositoryApplication {
            unlisted: true,
            ..app.clone()
        }],
    ] {
        assert_eq!(
            default_recipe_for_request(&principal(), &catalog, &env, &[], false),
            Err(UnsupportedStartupRecipe::InternalApplication)
        );
    }
    assert_eq!(
        default_recipe_for_request(&principal(), &[app.clone(), app], &env, &[], false),
        Err(UnsupportedStartupRecipe::InvalidCatalog)
    );
}

#[test]
fn optional_slots_default_empty_and_background_halves_never_supply_startup_argv() {
    let catalog = [RepositoryApplication {
        open_path: true,
        command_argv: true,
        background: true,
        ..app("fixture-app")
    }];
    let env = BTreeMap::from([(
        "FIXTURE_TICKET".into(),
        ApplicationValue::OptionalLaunchParameter {
            name: "ticket".into(),
            prefix: String::new(),
            suffix: String::new(),
        },
    )]);
    let resolved = resolve_default_recipe(&record(&catalog, &env), &catalog, &env).unwrap();
    assert!(resolved.spec.background.is_some());
    assert!(validate_launch_parameters(&resolved.spec, &BTreeMap::new()).is_ok());
    let target = fixture_target(&resolved);
    assert_eq!(target.command, ["/registry/fixture-app"]);
    assert!(target.dbus_name.is_none());
    assert!(target.path.as_os_str().is_empty());
}

#[test]
fn required_environment_parameter_fails_closed_even_for_a_catalog_default() {
    let env = BTreeMap::from([(
        "FIXTURE_REQUIRED".into(),
        ApplicationValue::LaunchParameter {
            name: "required".into(),
            prefix: String::new(),
            suffix: String::new(),
        },
    )]);
    assert_eq!(
        default_recipe_for_request(&principal(), &[app("fixture-app")], &env, &[], false),
        Err(UnsupportedStartupRecipe::ParametersRequired)
    );
}

#[test]
fn caller_argv_and_dbus_activation_are_not_parameterless_default_recipes() {
    let catalog = [RepositoryApplication {
        command_argv: true,
        ..app("fixture-app")
    }];
    let env = BTreeMap::new();
    for argv in [
        vec!["fixture-app".into()],
        vec!["/bin/sh".into(), "-c".into(), "true".into()],
    ] {
        assert_eq!(
            default_recipe_for_request(&principal(), &catalog, &env, &argv, false),
            Err(UnsupportedStartupRecipe::CustomCommand)
        );
    }
    assert_eq!(
        default_recipe_for_request(&principal(), &catalog, &env, &[], true),
        Err(UnsupportedStartupRecipe::DbusActivation)
    );
}

#[test]
fn changed_full_launch_spec_expires_approval_but_titles_do_not() {
    let env = BTreeMap::new();
    let original = app("fixture-app");
    let record = record(std::slice::from_ref(&original), &env);
    for changed in [
        RepositoryApplication {
            artifact: "different-program".into(),
            ..original.clone()
        },
        RepositoryApplication {
            command_argv: true,
            ..original.clone()
        },
        RepositoryApplication {
            xwayland: true,
            ..original.clone()
        },
        RepositoryApplication {
            background: true,
            ..original.clone()
        },
    ] {
        assert_eq!(
            resolve_default_recipe(&record, &[changed], &env),
            Err(UnsupportedStartupRecipe::RecipeChanged)
        );
    }
    let changed_env = BTreeMap::from([(
        "FIXTURE_MODE".into(),
        ApplicationValue::Literal { text: "new".into() },
    )]);
    assert_eq!(
        resolve_default_recipe(&record, std::slice::from_ref(&original), &changed_env),
        Err(UnsupportedStartupRecipe::RecipeChanged)
    );
    let renamed = RepositoryApplication {
        title: "Renamed".into(),
        ..original
    };
    assert_eq!(
        resolve_default_recipe(&record, &[renamed], &env)
            .unwrap()
            .title,
        "Renamed"
    );
}

#[test]
fn record_identity_and_recipe_digest_are_revalidated() {
    let catalog = [app("fixture-app")];
    let env = BTreeMap::new();
    let mut record = record(&catalog, &env);
    record.recipe.application_id = RegisteredPrincipalId::new("some-other-app").unwrap();
    assert_eq!(
        resolve_default_recipe(&record, &catalog, &env),
        Err(UnsupportedStartupRecipe::InvalidRecord)
    );
    record.recipe.application_id = record.principal.clone();
    record.recipe.recipe_digest = "0".repeat(64);
    assert_eq!(
        resolve_default_recipe(&record, &catalog, &env),
        Err(UnsupportedStartupRecipe::RecipeChanged)
    );
    record.recipe.recipe_digest = "UPPERCASE".into();
    assert_eq!(
        resolve_default_recipe(&record, &catalog, &env),
        Err(UnsupportedStartupRecipe::InvalidRecord)
    );
}

#[test]
fn namespaced_session_key_cannot_alias_an_xdg_basename_or_reset_with_recipe_changes() {
    let recipe = resolved();
    assert_eq!(recipe.ledger_key(), "registered/fixture-app");
    assert_eq!(
        Path::new(&recipe.ledger_key()).file_name().unwrap(),
        "fixture-app"
    );
    let mut changed = recipe.clone();
    changed.record.recipe.recipe_digest = "1".repeat(64);
    assert_eq!(recipe.ledger_key(), changed.ledger_key());
}

#[test]
fn no_runtime_executable_guess_can_prove_duplicate_absence() {
    let recipe = resolved();
    assert!(recipe.observation_target(None).is_none());
    for path in [
        "relative/fixture-app",
        "/registry/../fixture-app",
        "/leases/7/executable",
        "/",
    ] {
        assert!(recipe.observation_target(Some(Path::new(path))).is_none());
    }
    let absent = evidence(Presence::Absent);
    let mut ctx = context(&absent);
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::DuplicateUnknown
    );
    ctx.mode = StartupMode::Separate;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::Ready
    );
}

#[test]
fn a_grant_rescan_or_reload_after_bootstrap_never_adds_an_automatic_start() {
    let recipe = resolved();
    let absent = evidence(Presence::Absent);
    let target = fixture_target(&recipe);
    let mut ctx = context(&absent);
    ctx.target = Some(&target);
    assert_eq!(
        bootstrap_decision(&recipe, false, Some(&recipe.record), &ctx),
        ManagedStartupDecision::Ready
    );
    assert_eq!(
        bootstrap_decision(&recipe, true, Some(&recipe.record), &ctx),
        ManagedStartupDecision::NextSession
    );
    // New approval is deferred even while the initial scan is still pending.
    assert_eq!(
        bootstrap_decision(&recipe, false, None, &ctx),
        ManagedStartupDecision::NextSession
    );
    let disabled_at_start = ManagedStartupEntry {
        enabled: false,
        ..recipe.record.clone()
    };
    assert_eq!(
        bootstrap_decision(&recipe, false, Some(&disabled_at_start), &ctx),
        ManagedStartupDecision::NextSession
    );
    let changed_at_start = ManagedStartupEntry {
        recipe: RegisteredStartupRecipe {
            recipe_digest: "1".repeat(64),
            ..recipe.record.recipe.clone()
        },
        ..recipe.record.clone()
    };
    assert_eq!(
        bootstrap_decision(&recipe, false, Some(&changed_at_start), &ctx),
        ManagedStartupDecision::NextSession
    );
    ctx.mode = StartupMode::Separate;
    assert_eq!(
        bootstrap_decision(&recipe, true, Some(&recipe.record), &ctx),
        ManagedStartupDecision::NextSession
    );
    // An already queued item may be rechecked after scanned became true.
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::Ready
    );
}

#[test]
fn both_disabled_choices_veto_even_an_explicit_separate_start() {
    let mut recipe = resolved();
    let absent = evidence(Presence::Absent);
    let mut ctx = context(&absent);
    ctx.mode = StartupMode::Separate;
    recipe.record.enabled = false;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::Disabled
    );
    recipe.record.enabled = true;
    ctx.mode = StartupMode::Disabled;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::Disabled
    );
}

#[test]
fn incomplete_catalog_and_hidden_overrides_cannot_be_bypassed_by_separate() {
    let recipe = resolved();
    let absent = evidence(Presence::Absent);
    let mut ctx = context(&absent);
    ctx.mode = StartupMode::Separate;
    ctx.xdg_complete = false;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::IncompleteCatalog
    );
    ctx.xdg_complete = true;
    let hidden = hidden_xdg("fixture-app.desktop");
    let rows = [xdg_choice(&hidden, StartupMode::Once)];
    ctx.xdg = &rows;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::XdgVeto {
            id: hidden.id.clone()
        }
    );
}

#[test]
fn exact_xdg_recipes_keep_ownership_and_any_equivalent_disabled_row_wins() {
    let recipe = resolved();
    let absent = evidence(Presence::Absent);
    let target = fixture_target(&recipe);
    let enabled = xdg("another-name.desktop", &["/registry/fixture-app"], None);
    let disabled = xdg("disabled-copy.desktop", &["/registry/fixture-app"], None);
    let mut ctx = context(&absent);
    ctx.target = Some(&target);
    let enabled_rows = [xdg_choice(&enabled, StartupMode::Separate)];
    ctx.xdg = &enabled_rows;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::XdgOwnsLaunch {
            id: enabled.id.clone()
        }
    );
    let all_rows = [
        xdg_choice(&enabled, StartupMode::Separate),
        xdg_choice(&disabled, StartupMode::Disabled),
    ];
    ctx.xdg = &all_rows;
    ctx.mode = StartupMode::Separate;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::XdgVeto {
            id: disabled.id.clone()
        }
    );
}

#[test]
fn trusted_hidden_aliases_veto_without_matching_unrelated_xdg_commands() {
    let recipe = resolved();
    let absent = evidence(Presence::Absent);
    let hidden = hidden_xdg("org.example.App.desktop");
    let rows = [xdg_choice(&hidden, StartupMode::Once)];
    let mut ctx = context(&absent);
    ctx.mode = StartupMode::Separate;
    ctx.xdg = &rows;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::Ready
    );
    ctx.xdg_aliases = &["org.example.App.desktop"];
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::XdgVeto {
            id: hidden.id.clone()
        }
    );
}

#[test]
fn existing_session_attempts_share_once_equivalence_and_keep_separate_semantics() {
    let recipe = resolved();
    let absent = evidence(Presence::Absent);
    let target = fixture_target(&recipe);
    let mut ctx = context(&absent);
    ctx.target = Some(&target);
    let other_attempts = [StartupAttemptEvidence {
        key: "other.desktop",
        command: &target.command,
        dbus_name: None,
    }];
    ctx.attempts = &other_attempts;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::EquivalentAttempted
    );
    ctx.mode = StartupMode::Separate;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::Ready
    );
    let key = recipe.ledger_key();
    let own_attempts = [StartupAttemptEvidence {
        key: &key,
        command: &[],
        dbus_name: None,
    }];
    ctx.attempts = &own_attempts;
    assert_eq!(
        attempt_decision(&recipe, &ctx),
        ManagedStartupDecision::AlreadyAttempted
    );
}

#[test]
fn once_uses_only_absent_evidence_while_separate_requires_an_explicit_choice() {
    let recipe = resolved();
    let target = fixture_target(&recipe);
    for (presence, expected) in [
        (Presence::Absent, ManagedStartupDecision::Ready),
        (Presence::Running, ManagedStartupDecision::AlreadyRunning),
        (Presence::Unknown, ManagedStartupDecision::DuplicateUnknown),
    ] {
        let evidence = evidence(presence);
        let mut ctx = context(&evidence);
        ctx.target = Some(&target);
        assert_eq!(attempt_decision(&recipe, &ctx), expected);
        ctx.mode = StartupMode::Separate;
        assert_eq!(
            attempt_decision(&recipe, &ctx),
            ManagedStartupDecision::Ready
        );
    }
}
