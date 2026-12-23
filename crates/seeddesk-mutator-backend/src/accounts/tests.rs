use super::*;
use crate::tests_prelude::*;
use seeddesk_workflow::provider_usage::{UsageWindow, USAGE_STALE_AFTER_MS};
use std::time::Duration;

const OTHER: &str = "11111111111111111111111111111111";
const CHAT: &str = "22222222222222222222222222222222";
/// An identity that sorts after every other one here, so a test listing it
/// early can tell the order accounts are listed in from the order they sort in.
const SORTS_LAST: &str = "99999999999999999999999999999999";

fn weekly_window(
    scope: Option<&str>,
    used_percent: u32,
    resets_at_unix_ms: Option<u64>,
) -> UsageWindow {
    UsageWindow {
        label: "weekly".into(),
        scope: scope.map(str::to_owned),
        used_percent,
        resets_at_unix_ms,
    }
}

fn basic_reading(
    probe_unix_ms: u64,
    label: &str,
    identity: Option<&str>,
    windows: Vec<UsageWindow>,
) -> AccountReading {
    AccountReading {
        probe_unix_ms,
        label: label.into(),
        identity: identity.map(str::to_owned),
        windows,
        limit_resets_available: None,
        credits_balance: None,
        model_access: None,
        codex_capacity: None,
    }
}

fn codex_accounts(accounts: Vec<ProviderAccount>) -> ProviderAccounts {
    ProviderAccounts {
        schema: 1,
        accounts,
    }
}

#[track_caller]
fn codex_store() -> (TempDir, AccountsStore) {
    let temporary = tempfile::tempdir().unwrap();
    let store = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
    (temporary, store)
}

#[track_caller]
fn codex_store_with_default_auth() -> (TempDir, AccountsStore, PathBuf) {
    let (temporary, store) = codex_store();
    let home = store.default_home.clone();
    fs::create_dir(&home).unwrap();
    seeddesk_atomic_file::write(
        home.join("auth.json"),
        r#"{"tokens":{"account_id":"default"}}"#,
    )
    .unwrap();
    (temporary, store, home)
}

#[track_caller]
fn store_account(store: &AccountsStore, id: &str) -> ProviderAccount {
    store.read().unwrap().account(id).unwrap().clone()
}

fn account(id: &str, weekly: u32, session: u32, now: u64) -> ProviderAccount {
    let mut account = ProviderAccount::default_account(AccountProvider::Codex.label());
    account.id = id.into();
    account.label = format!("{id}@example.invalid");
    account.identity = Some(id.into());
    account.usage.record_reading(
        vec![
            weekly_window(None, 100 - weekly, Some(now + 604_800_000)),
            UsageWindow {
                label: "5h".into(),
                scope: None,
                used_percent: 100 - session,
                resets_at_unix_ms: Some(now + 18_000_000),
            },
        ],
        now,
    );
    account
}

/// Guards against tests hitting the real user's discovered account store, which caused test usage
/// waits to fence the user's default account and test answers to follow their quota.
#[test]
fn a_unit_test_never_reaches_the_account_store_of_the_person_running_it() {
    // The test runtime places temp_dir inside its private HOME, so checking "outside home" no
    // longer separates them; the store must be this process's own, not where provider state lives.
    let own = std::env::temp_dir().join(format!("seeddesk-mutator-test-{}", std::process::id()));
    for provider in AccountProvider::ALL {
        let store = AccountsStore::discover(provider).unwrap();
        let theirs = match provider {
            AccountProvider::Codex => codex_home_directory(),
            AccountProvider::Claude => claude_configuration_directory(),
            AccountProvider::Gemini => gemini_home_directory(),
        }
        .unwrap();
        assert!(
            store.default_home.starts_with(&own)
                && store.default_account_record.starts_with(&own)
                && !store.default_home.starts_with(&theirs)
                && !store.default_account_record.starts_with(&theirs),
            "{} tests discovered {} and {}, beside {}",
            provider.label(),
            store.default_home.display(),
            store.default_account_record.display(),
            theirs.display()
        );
        assert!(!store.is_configured());
    }
}

/// Run the reported portals regression through Cargo's actual test runtime,
/// with configured outer accounts. Check direct provider lookups too: the
/// account-discovery seal above must not hide a missing runtime boundary.
#[test]
fn cargo_test_runtime_keeps_configured_provider_homes_untouched() {
    const FIXTURE: &str = "SEEDDESK_TEST_OUTER_PROVIDER_HOME";
    const THIS_TEST: &str =
        "accounts::tests::cargo_test_runtime_keeps_configured_provider_homes_untouched";
    if let Some(outer) = std::env::var_os(FIXTURE) {
        let outer = PathBuf::from(outer);
        let home = agent_home_directory().unwrap();
        assert!(
            !home.starts_with(&outer),
            "the test inherited the outer home"
        );
        for provider_home in [
            claude_configuration_directory().unwrap(),
            codex_home_directory().unwrap(),
        ] {
            assert!(provider_home.starts_with(&home));
            assert!(!provider_home
                .join("seeddesk-accounts/accounts.json")
                .exists());
            assert!(!provider_home.join(".credentials.json").exists());
            assert!(!provider_home.join("config.toml").exists());
            seeddesk_atomic_file::write(provider_home.join("test-owned-state"), "private").unwrap();
        }
        seeddesk_atomic_file::write(outer.join("observed-home"), home.as_os_str().as_bytes())
            .unwrap();
        return;
    }

    let temporary = tempfile::tempdir().unwrap();
    let outer = temporary.path();
    let mut originals = Vec::new();
    for (provider, relative) in [
        (AccountProvider::Claude, ".claude"),
        (AccountProvider::Codex, ".codex"),
    ] {
        let provider_home = outer.join(relative);
        let store = AccountsStore::at(provider, provider_home.clone());
        fs::create_dir_all(&store.directory).unwrap();
        let mut accounts = ProviderAccounts::new(provider.label());
        let mut exhausted = ProviderAccount::default_account(provider.label());
        exhausted.id = OTHER.into();
        exhausted
            .failures
            .insert(AgentModel::ClaudeOpus.id().into(), now_unix_ms());
        accounts.accounts.push(exhausted);
        for (path, bytes) in [
            (
                store.directory.join("accounts.json"),
                serde_json::to_vec(&accounts).unwrap(),
            ),
            (
                provider_home.join(".credentials.json"),
                b"synthetic credentials".to_vec(),
            ),
            (
                provider_home.join("config.toml"),
                b"synthetic configuration".to_vec(),
            ),
        ] {
            seeddesk_atomic_file::write(&path, &bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            originals.push((path, bytes, modified));
        }
        assert!(store.is_configured());
        assert_eq!(store.read().unwrap().accounts.len(), 2);
    }
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/rust_test_runtime.py");
    let output = Command::new("/usr/bin/python3")
        .arg("-B")
        .arg(runtime)
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            THIS_TEST,
            "portals::tests::usage_capacity_restarts_the_exact_turn_only_after_the_merge_fence_allows_it",
        ])
        .env(FIXTURE, outer)
        .env("HOME", outer)
        .env("CLAUDE_CONFIG_DIR", outer.join(".claude"))
        .env("CODEX_HOME", outer.join(".codex"))
        .output()
        .unwrap();
    for (path, bytes, modified) in originals {
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes,
            "{} changed",
            path.display()
        );
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("2 passed; 0 failed"), "{stdout}");
    let private_home = fs::read_to_string(outer.join("observed-home")).unwrap();
    assert!(
        !Path::new(&private_home).exists(),
        "the runtime retained its private home"
    );
}

#[test]
fn codex_accounts_drain_weekly_allowance_and_keep_existing_conversations() {
    let now = 1_000_000;
    let model = AgentModel::CodexSol;
    let mut accounts = codex_accounts(vec![
        account("default", 40, 1, now),
        account(OTHER, 10, 90, now),
    ]);
    assert_eq!(accounts.select(model, now).unwrap().id, OTHER);
    assert_eq!(
        accounts
            .for_conversation(Some("default"), model, now)
            .unwrap()
            .id,
        "default"
    );
    accounts.accounts[1].usage.windows[1].used_percent = 100;
    assert_eq!(accounts.select(model, now).unwrap().id, "default");
    accounts.accounts[0].usage.windows[0].used_percent = 100;
    assert!(accounts.select(model, now).is_none());
    accounts.accounts[1].usage.windows[1].used_percent = 5;
    assert_eq!(
        accounts
            .for_conversation(Some("default"), model, now)
            .unwrap()
            .id,
        OTHER
    );
    accounts.accounts[1].enabled = false;
    assert!(accounts.select(model, now).is_none());
}

/// A new chat takes a whole week where one is still free, and only drains
/// a part-spent one once every account has been spent from. Every week here
/// starts over at the same moment, so the least allowance left is drained.
#[test]
fn accounts_take_a_whole_week_before_draining_a_part_spent_one() {
    let now = 1_000_000;
    let model = AgentModel::CodexSol;
    let mut accounts = codex_accounts(vec![
        account("default", 40, 90, now),
        account(SORTS_LAST, 100, 90, now),
        account(OTHER, 100, 90, now),
    ]);
    assert_eq!(
        accounts.select(model, now).unwrap().id,
        SORTS_LAST,
        "the first whole week listed is taken, not the most drained account \
         and not the identity that sorts first"
    );

    // An account whose reading has gone stale has an allowance nobody knows,
    // so even a whole week it last showed is never taken.
    let mut stale = account(CHAT, 100, 90, now);
    stale.usage.read_unix_ms = Some(now - USAGE_STALE_AFTER_MS - 1);
    accounts.accounts.insert(0, stale);
    assert_eq!(accounts.select(model, now).unwrap().id, SORTS_LAST);

    accounts.accounts[2].usage.windows[0].used_percent = 1;
    assert_eq!(accounts.select(model, now).unwrap().id, OTHER);

    // With no whole week left anywhere and every week starting over
    // together, the most drained account is finished first.
    accounts.accounts[3].usage.windows[0].used_percent = 1;
    assert_eq!(accounts.select(model, now).unwrap().id, "default");

    // Accounts that are level fall back to their identities, and once every
    // current reading is spent none is chosen: not the stale one either.
    accounts.accounts[1].usage.windows[0].used_percent = 100;
    assert_eq!(accounts.select(model, now).unwrap().id, OTHER);
    for account in accounts.accounts.iter_mut().skip(1) {
        account.usage.windows[0].used_percent = 100;
    }
    assert!(accounts.select(model, now).is_none());
}

/// Accounts given priority are where a new chat starts whenever one of them
/// can serve its model, by the ordinary rule among themselves, and the rest
/// only once none of them can. A chat already running keeps its account.
#[test]
fn a_new_chat_prefers_the_accounts_given_priority() {
    let now = 1_000_000;
    let model = AgentModel::CodexSol;
    let mut accounts = codex_accounts(vec![
        account("default", 100, 90, now),
        account(OTHER, 40, 90, now),
        account(CHAT, 20, 90, now),
    ]);
    assert_eq!(accounts.select(model, now).unwrap().id, "default");

    accounts.accounts[1].priority = true;
    assert_eq!(
        accounts.select(model, now).unwrap().id,
        OTHER,
        "a part-spent account with priority is taken before a whole week without"
    );
    assert_eq!(
        accounts
            .for_conversation(Some("default"), model, now)
            .unwrap()
            .id,
        "default",
        "priority never moves a chat already running"
    );
    assert_eq!(
        accounts.for_conversation(None, model, now).unwrap().id,
        OTHER
    );

    accounts.accounts[2].priority = true;
    assert_eq!(accounts.select(model, now).unwrap().id, CHAT);

    accounts.accounts[2].usage.windows[1].used_percent = 100;
    assert_eq!(accounts.select(model, now).unwrap().id, OTHER);
    accounts.accounts[1].enabled = false;
    assert_eq!(accounts.select(model, now).unwrap().id, "default");

    accounts.accounts[1].enabled = true;
    for account in &mut accounts.accounts {
        account.priority = false;
    }
    assert_eq!(accounts.select(model, now).unwrap().id, "default");
}

#[test]
fn priority_is_kept_with_the_account_and_absent_from_lists_without_it() {
    for provider in AccountProvider::ALL {
        let temporary = tempfile::tempdir().unwrap();
        let store = AccountsStore::at(provider, temporary.path().join("home"));
        store
            .register(account(OTHER, 10, 90, now_unix_ms()))
            .unwrap();
        let saved = || fs::read_to_string(store.directory.join("accounts.json")).unwrap();
        assert!(
            !saved().contains("priority"),
            "a list nobody gave priority reads exactly as it did before priority existed"
        );

        store.toggle_priority(OTHER).unwrap();
        let reopened = AccountsStore::at(provider, store.default_home.clone());
        let listed = reopened.read().unwrap();
        assert!(listed.account(OTHER).unwrap().priority);
        assert!(!listed.account(DEFAULT_ACCOUNT).unwrap().priority);

        store.toggle_priority(DEFAULT_ACCOUNT).unwrap();
        assert!(
            store
                .read()
                .unwrap()
                .account(DEFAULT_ACCOUNT)
                .unwrap()
                .priority
        );
        store.toggle_priority(OTHER).unwrap();
        store.toggle_priority(DEFAULT_ACCOUNT).unwrap();
        assert!(store
            .read()
            .unwrap()
            .accounts
            .iter()
            .all(|account| !account.priority));
        assert!(store
            .toggle_priority(CHAT)
            .unwrap_err()
            .to_string()
            .contains("no longer present"));
    }
}

#[test]
fn codex_accounts_require_fresh_capacity_after_a_quota_failure() {
    let now = 1_000_000;
    let model = AgentModel::CodexSol;
    let mut account = account(OTHER, 10, 90, now);
    account.failures.insert(model.id().into(), now);
    assert!(account.weekly_remaining(model, now + 100_000).is_none());
    account.usage.read_unix_ms = Some(now + 1);
    assert!(account.weekly_remaining(model, now + 1).is_none());
    assert_eq!(account.weekly_remaining(model, now + 60_000), Some(10));
    assert!(account
        .weekly_remaining(model, now + USAGE_STALE_AFTER_MS + 2)
        .is_none());
    account
        .usage
        .windows
        .push(weekly_window(Some(model.id()), 100, None));
    assert!(account.weekly_remaining(model, now + 60_000).is_none());
    assert_eq!(
        account.weekly_remaining(AgentModel::CodexAstra, now + 60_000),
        Some(10)
    );
}

/// The order an account is listed in is the person's own: moving one up or
/// down is kept, an account already at that end of the list stays there, and
/// an account no longer listed is refused plainly.
#[test]
fn accounts_are_moved_up_and_down_their_list() {
    let (_temporary, store) = codex_store();
    let now = now_unix_ms();
    store.register(account(OTHER, 10, 90, now)).unwrap();
    store.register(account(CHAT, 10, 90, now)).unwrap();
    let order = || {
        AccountsStore::at(AccountProvider::Codex, store.default_home.clone())
            .read()
            .unwrap()
            .accounts
            .into_iter()
            .map(|account| account.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(), [DEFAULT_ACCOUNT, OTHER, CHAT]);

    store.move_account(CHAT, true).unwrap();
    assert_eq!(order(), [DEFAULT_ACCOUNT, CHAT, OTHER]);
    store.move_account(CHAT, true).unwrap();
    assert_eq!(order(), [CHAT, DEFAULT_ACCOUNT, OTHER]);
    store.move_account(CHAT, true).unwrap();
    assert_eq!(
        order(),
        [CHAT, DEFAULT_ACCOUNT, OTHER],
        "the first stays first"
    );

    store.move_account(DEFAULT_ACCOUNT, false).unwrap();
    assert_eq!(order(), [CHAT, OTHER, DEFAULT_ACCOUNT]);
    store.move_account(DEFAULT_ACCOUNT, false).unwrap();
    assert_eq!(
        order(),
        [CHAT, OTHER, DEFAULT_ACCOUNT],
        "the last stays last"
    );

    assert!(store
        .move_account(SORTS_LAST, true)
        .unwrap_err()
        .to_string()
        .contains("no longer present"));
    assert_eq!(order(), [CHAT, OTHER, DEFAULT_ACCOUNT]);
}

#[test]
fn codex_accounts_store_retains_pauses_and_refuses_duplicate_logins() {
    let (_temporary, store) = codex_store();
    let entry = account(OTHER, 10, 90, now_unix_ms());
    store.register(entry.clone()).unwrap();
    store.toggle(OTHER).unwrap();
    let reopened = AccountsStore::at(AccountProvider::Codex, store.default_home.clone());
    assert!(!reopened.read().unwrap().account(OTHER).unwrap().enabled);
    let mut duplicate = entry;
    duplicate.id = "33333333333333333333333333333333".into();
    assert!(store
        .register(duplicate)
        .unwrap_err()
        .to_string()
        .contains("already connected"));
    assert!(store.profile("../auth.json").is_err());
    assert_eq!(
        fs::metadata(store.directory.join("accounts.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn codex_accounts_are_read_by_the_name_they_were_given_and_keep_it() {
    let (_temporary, store) = codex_store();
    let now = now_unix_ms();
    store.register(account(OTHER, 10, 90, now)).unwrap();

    let listed = store_account(&store, OTHER);
    assert_eq!(listed.name, None);
    assert_eq!(listed.display_name(), format!("{OTHER}@example.invalid"));

    store.rename(OTHER, "  Work\taccount  ").unwrap();
    let named = store_account(&store, OTHER);
    assert_eq!(
        named.name.as_deref(),
        Some("Work account"),
        "a typed name is stored as one line with its spacing collapsed"
    );
    assert_eq!(named.display_name(), "Work account");

    // A usage reading refreshes the address and the meters and never the
    // name, which is this window's own choice.
    let mut reading = basic_reading(
        now_unix_ms(),
        "renamed@example.invalid",
        Some(OTHER),
        vec![weekly_window(None, 20, Some(now + 604_800_000))],
    );
    reading.limit_resets_available = Some(2);
    reading.credits_balance = Some("12500".into());
    reading.codex_capacity = Some(seeddesk_workflow::provider_usage::CodexCapacity {
        credits: Some(seeddesk_workflow::provider_usage::CodexCredits {
            has_credits: true,
            unlimited: false,
        }),
        refused_scopes: Vec::new(),
        included_allowed: None,
    });
    store.record_reading(OTHER, Ok(reading)).unwrap();
    let refreshed = store_account(&store, OTHER);
    assert_eq!(refreshed.label, "renamed@example.invalid");
    assert_eq!(refreshed.display_name(), "Work account");
    assert_eq!(refreshed.limit_resets_available, Some(2));
    assert_eq!(refreshed.credits_balance.as_deref(), Some("12500"));
    assert!(refreshed
        .usage
        .codex_capacity
        .as_ref()
        .unwrap()
        .credits
        .as_ref()
        .unwrap()
        .usable());

    store.rename(OTHER, &"n".repeat(200)).unwrap();
    assert_eq!(
        store_account(&store, OTHER).display_name().chars().count(),
        MAX_ACCOUNT_NAME_CHARACTERS
    );
    store.rename(OTHER, "   ").unwrap();
    let cleared = store_account(&store, OTHER);
    assert_eq!(cleared.name, None);
    assert_eq!(cleared.display_name(), "renamed@example.invalid");
    assert!(store
        .rename("44444444444444444444444444444444", "gone")
        .unwrap_err()
        .to_string()
        .contains("no longer present"));
}

#[test]
fn a_codex_account_row_meters_both_windows_and_names_its_resets() {
    let now = 1_786_200_000_000;
    let mut account = account(OTHER, 53, 0, now);
    account.limit_resets_available = Some(2);
    account.credits_balance = Some("12500.25".into());

    // The included week is available, but the short window is exhausted.
    // Keep both visible so credit fallback is understandable per account.
    let row = account_usage_row(AccountProvider::Codex, &account, now);
    assert_eq!(row.remaining_percent, None);
    assert!(row.window.is_empty());
    assert_eq!(
        row.submeters
            .iter()
            .map(|meter| (meter.label.as_str(), meter.remaining_percent))
            .collect::<Vec<_>>(),
        [("weekly", 53), ("5h", 0)]
    );
    assert_eq!(row.limit_resets_available, Some(2));
    assert_eq!(row.credits_balance.as_deref(), Some("12500.25"));
    assert_eq!(
        row.account_label.as_deref(),
        Some(format!("{OTHER}@example.invalid").as_str())
    );

    account.name = Some("Work".into());
    let renamed = account_usage_row(AccountProvider::Codex, &account, now);
    assert_eq!(
        renamed.account_label.as_deref(),
        Some("Work"),
        "the name a person gave the account is what the panel reads it by"
    );
    assert_eq!(renamed.submeters, row.submeters);

    account.enabled = false;
    assert_eq!(
        account_usage_row(AccountProvider::Codex, &account, now)
            .account_label
            .as_deref(),
        Some("Work · paused")
    );
}

#[test]
fn codex_accounts_native_resume_fallback_has_a_durable_replacement_boundary() {
    let (temporary, store) = test_chat_store();
    let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
    let selected = account(OTHER, 10, 90, now_unix_ms());
    let original = AgentSession {
        schema: CHAT_SIDECAR_SCHEMA,
        backend: crate::RecordedBackend::Codex,
        id: "original-thread".into(),
    };
    store.write_agent_session(CHAT, &original).unwrap();
    seeddesk_atomic_file::write(
        store.log_path(CHAT),
        "earlier conversation with a compacted-history marker\n",
    )
    .unwrap();
    let mut context = CodexSessionContext::for_test(
        store.clone(),
        CHAT.into(),
        accounts,
        selected,
        CodexSessionBinding {
            account: "default".into(),
            thread: original.id.clone(),
            native_from_account: Some("default".into()),
            ..Default::default()
        },
    );
    let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::CodexSol));
    chat.spend
        .codex_usd
        .insert(AgentModel::CodexSol.context_key().into(), 1.25);
    for unrelated in [
        "usage limit reached",
        "401 unauthorized",
        "network timeout",
        "model at capacity",
    ] {
        assert!(!context.request_fallback(unrelated, &chat).unwrap());
    }
    assert!(context
        .request_fallback("invalid_encrypted_content", &chat)
        .unwrap());
    assert!(context.resume_thread().is_none());
    assert_eq!(context.binding.prior_spend, 1.25);
    context.cancel_automatic_fallback().unwrap();
    assert!(context.binding.automatic_fallback_cancelled);
    context.ready("replacement-thread", None).unwrap();
    assert!(context.binding.needs_history);
    assert!(context.permits_replacement("original-thread", "replacement-thread"));
    assert!(!context.permits_replacement("unrelated-thread", "replacement-thread"));
    // A crash here leaves the old native record plus a durable authorization
    // for exactly this replacement. Repeating that one publication is safe.
    let replacement = AgentSession {
        id: "replacement-thread".into(),
        ..original.clone()
    };
    context.replace_session(&original, &replacement).unwrap();
    context.replace_session(&original, &replacement).unwrap();
    assert_eq!(store.read_agent_session(CHAT).unwrap(), Some(replacement));
    assert!(context
        .history_instructions()
        .unwrap()
        .unwrap()
        .contains("earlier agent's responses"));
    context.confirmed_turn().unwrap();
    assert_eq!(context.history_instructions().unwrap(), None);
    assert!(context.binding.native_from_account.is_none());
}

pub use super::test_fixtures::{fake_account_server, SPENT_LIMIT_RESETS};

fn await_login(login: &CodexLogin, waiting: bool) -> LoginProgress {
    let deadline = test_deadline(Duration::from_secs(30));
    login
        .await_progress(
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
            |progress| {
                matches!(
                    progress,
                    LoginProgress::Connected | LoginProgress::Failed(_) | LoginProgress::Cancelled
                ) || waiting && matches!(progress, LoginProgress::Waiting { .. })
            },
        )
        .unwrap_or_else(|| panic!("sign-in worker did not finish: {:?}", login.progress()))
}

#[track_caller]
fn start_codex_login(
    directory: &Path,
    store: &AccountsStore,
    mode: &str,
    repairing: Option<&str>,
) -> CodexLogin {
    let executable = fake_account_server(directory, mode);
    CodexLogin::start(store.clone(), executable, repairing.map(str::to_owned)).unwrap()
}

#[track_caller]
fn run_codex_login(
    directory: &Path,
    store: &AccountsStore,
    mode: &str,
    repairing: Option<&str>,
) -> LoginProgress {
    let login = start_codex_login(directory, store, mode, repairing);
    await_login(&login, false)
}

#[test]
fn codex_accounts_device_sign_in_is_isolated_and_accepts_an_exhausted_account() {
    let (temporary, store, home) = codex_store_with_default_auth();
    let original = r#"{"tokens":{"account_id":"default"}}"#;
    assert_eq!(
        run_codex_login(temporary.path(), &store, "success", None),
        LoginProgress::Connected
    );
    let registry = store.read().unwrap();
    assert_eq!(registry.accounts.len(), 2);
    assert_eq!(
        fs::read_to_string(home.join("auth.json")).unwrap(),
        original
    );
    let added = &registry.accounts[1];
    assert_eq!(added.label, "other@example.invalid");
    assert_eq!(
        added.security_access(SecurityOffering::DaybreakBlue, now_unix_ms()),
        SecurityAccess::Available
    );
    assert_eq!(
        registry.accounts[0].security_access(SecurityOffering::DaybreakBlue, now_unix_ms()),
        SecurityAccess::Unavailable
    );
    assert_eq!(
        best_security_model(&registry, now_unix_ms()),
        Some(AgentModel::CodexSol6Blue)
    );
    assert!(store
        .profile(&added.id)
        .unwrap()
        .join("auth.json")
        .is_file());
    assert!(registry
        .select(AgentModel::CodexSol, now_unix_ms())
        .is_none());
    assert!(
        matches!(run_codex_login(temporary.path(), &store, "duplicate", None), LoginProgress::Failed(error) if error.contains("already connected"))
    );
    assert_eq!(store.read().unwrap().accounts.len(), 2);
}

#[test]
fn codex_accounts_cancelled_sign_in_removes_its_unlisted_credentials() {
    let (temporary, store) = codex_store();
    let login = start_codex_login(temporary.path(), &store, "wait", None);
    assert!(matches!(
        await_login(&login, true),
        LoginProgress::Waiting { .. }
    ));
    login.cancel();
    assert_eq!(await_login(&login, false), LoginProgress::Cancelled);
    assert_eq!(store.read().unwrap().accounts.len(), 1);
    assert!(!fs::read_dir(store.directory).unwrap().any(|entry| entry
        .unwrap()
        .file_type()
        .unwrap()
        .is_dir()));
}

#[test]
fn codex_accounts_successful_sign_in_survives_unavailable_usage() {
    for mode in ["usage-error", "no-windows"] {
        let (temporary, store) = codex_store();
        assert_eq!(
            run_codex_login(temporary.path(), &store, mode, None),
            LoginProgress::Connected
        );
        let registry = store.read().unwrap();
        assert_eq!(registry.accounts.len(), 2);
        let added = &registry.accounts[1];
        assert_eq!(added.label, "other@example.invalid");
        assert!(added.usage.failure.is_some());
        assert!(added.usage.read_unix_ms.is_none());
        assert!(added.usage.windows.is_empty());
        assert!(store
            .profile(&added.id)
            .unwrap()
            .join("auth.json")
            .is_file());

        let executable = fake_account_server(temporary.path(), "success");
        let reading = read_codex_account(&executable, &store.profile(&added.id).unwrap(), true);
        store.record_reading(&added.id, reading).unwrap();
        let refreshed = store.read().unwrap();
        assert_eq!(refreshed.accounts.len(), 2);
        assert!(refreshed.accounts[1].usage.failure.is_none());
        assert!(!refreshed.accounts[1].usage.windows.is_empty());
    }
}

fn added_codex_account(directory: &Path) -> (AccountsStore, String) {
    let store = AccountsStore::at(AccountProvider::Codex, directory.join("codex"));
    assert_eq!(
        run_codex_login(directory, &store, "success", None),
        LoginProgress::Connected
    );
    let id = store.read().unwrap().accounts[1].id.clone();
    (store, id)
}

/// Signing a listed Codex account in again keeps it where it is listed, with
/// its name, and makes it usable again: removing and adding it was the only
/// repair, and that lost both.
#[test]
fn codex_accounts_sign_in_again_keeps_the_listed_account() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, id) = added_codex_account(temporary.path());
    store.rename(&id, "Work").unwrap();
    store.note_signed_out(&id, now_unix_ms()).unwrap();
    let login = start_codex_login(temporary.path(), &store, "success", Some(&id));
    assert_eq!(login.repairing(), Some(id.as_str()));
    assert_eq!(await_login(&login, false), LoginProgress::Connected);
    let registry = store.read().unwrap();
    assert_eq!(registry.accounts.len(), 2);
    let account = registry.account(&id).unwrap();
    assert_eq!(account.display_name(), "Work");
    assert!(account.signed_out.is_none());
    assert!(account.usage.failure.is_none());
    assert!(store.profile(&id).unwrap().join("auth.json").is_file());
}

/// A device-code sign-in replaces whatever the profile held, so signing in
/// as another account must not leave the listed one quietly running on it.
#[test]
fn codex_accounts_sign_in_again_as_another_account_signs_it_out() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, id) = added_codex_account(temporary.path());
    let progress = run_codex_login(temporary.path(), &store, "duplicate", Some(&id));
    assert!(
        matches!(&progress, LoginProgress::Failed(error)
            if error.contains("This sign-in is default@example.invalid, not other@example.invalid")),
        "{progress:?}"
    );
    let registry = store.read().unwrap();
    assert_eq!(registry.accounts.len(), 2);
    let account = registry.account(&id).unwrap();
    assert!(account.signed_out.is_some());
    let profile = store.profile(&id).unwrap();
    assert!(profile.is_dir(), "the listed account keeps its profile");
    assert!(!profile.join("auth.json").exists());
}

/// Cancelling a sign-in again leaves the listed account and its profile as
/// they were, unlike a cancelled addition, whose new profile is removed.
#[test]
fn codex_accounts_cancelled_sign_in_again_keeps_the_profile() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, id) = added_codex_account(temporary.path());
    let login = start_codex_login(temporary.path(), &store, "wait", Some(&id));
    assert!(matches!(
        await_login(&login, true),
        LoginProgress::Waiting { .. }
    ));
    login.cancel();
    assert_eq!(await_login(&login, false), LoginProgress::Cancelled);
    assert!(store_account(&store, &id).signed_out.is_none());
    assert!(store.profile(&id).unwrap().join("auth.json").is_file());
}

/// The CLI's own login is signed in again in the person's terminal, never
/// replaced from Settings.
#[test]
fn codex_accounts_sign_in_again_refuses_the_cli_login() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, _) = added_codex_account(temporary.path());
    let executable = fake_account_server(temporary.path(), "success");
    assert!(CodexLogin::start(store, executable, Some(DEFAULT_ACCOUNT.to_owned())).is_err());
}

/// Guards against sign-in blocking on an existing account's reading, which stalled adding an
/// account for two round trips or their full bounded timeout when hung.
#[test]
fn codex_accounts_sign_in_does_not_wait_for_the_default_account_reading() {
    let (temporary, store, home) = codex_store_with_default_auth();
    // The fake answers the ordinary account's reading only once the test
    // writes to this FIFO.
    let release = std::ffi::CString::new(
        home.join("release-default")
            .into_os_string()
            .into_encoded_bytes(),
    )
    .unwrap();
    assert_eq!(unsafe { libc::mkfifo(release.as_ptr(), 0o600) }, 0);
    let login = start_codex_login(temporary.path(), &store, "gated-default", None);
    let deadline = test_deadline(Duration::from_secs(30));
    let progress = login
        .await_progress(
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
            |progress| *progress != LoginProgress::Starting,
        )
        .expect("the sign-in never left preparation while the ordinary account's reading stood");
    assert!(
        !matches!(progress, LoginProgress::Failed(_)),
        "the sign-in must not fail while the ordinary account is being read: {progress:?}"
    );
    drop(
        fs::OpenOptions::new()
            .write(true)
            .open(home.join("release-default"))
            .unwrap(),
    );
    assert_eq!(await_login(&login, false), LoginProgress::Connected);
    let registry = store.read().unwrap();
    assert_eq!(registry.accounts.len(), 2);
    assert_eq!(registry.accounts[1].label, "other@example.invalid");
    assert_eq!(registry.accounts[0].label, "default@example.invalid");
}

/// A refused reading of the ordinary account is a courtesy that failed, not a
/// reason to throw away credentials the person has just signed in with.
#[test]
fn codex_accounts_sign_in_survives_a_refused_default_account_reading() {
    let (temporary, store, _home) = codex_store_with_default_auth();
    assert_eq!(
        run_codex_login(temporary.path(), &store, "default-error", None),
        LoginProgress::Connected
    );
    let registry = store.read().unwrap();
    assert_eq!(registry.accounts.len(), 2);
    assert_eq!(registry.accounts[1].label, "other@example.invalid");
    assert!(
        registry.accounts[0].identity.is_none(),
        "a refused reading leaves the ordinary account exactly as it was"
    );
    assert!(store
        .profile(&registry.accounts[1].id)
        .unwrap()
        .join("auth.json")
        .is_file());
}

/// Guards against a race where the app-server reports device-code sign-in complete before
/// installing credentials, making an immediate read return account: null and discard a valid Codex
/// subscription.
#[test]
fn codex_accounts_sign_in_waits_for_the_account_the_login_just_made() {
    let (temporary, store) = codex_store();
    assert_eq!(
        run_codex_login(temporary.path(), &store, "unsettled", None),
        LoginProgress::Connected
    );
    let registry = store.read().unwrap();
    assert_eq!(registry.accounts.len(), 2);
    assert_eq!(registry.accounts[1].label, "other@example.invalid");
    assert!(registry.accounts[1].identity.is_some());
}

/// Distinguishes signed-out from unusable profiles: `account` is nullable rather than absent, so
/// `null` must deserialize as signed-out rather than an unrecognized account kind.
#[test]
fn codex_accounts_name_a_signed_out_profile_apart_from_an_unusable_one() {
    let (temporary, store) = codex_store();
    let home = store.profile(OTHER).unwrap();
    fs::create_dir_all(&home).unwrap();
    for (mode, expected) in [
        ("signed-out", "no account signed in"),
        ("api-key", "\"apiKey\" account"),
    ] {
        let error = read_codex_account(&fake_account_server(temporary.path(), mode), &home, true)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(expected), "{mode}: {error}");
    }
}

/// Codex names the reason it refused a sign-in in the completion itself.
/// Discarding it left the person with a retry and nothing to act on.
#[test]
fn codex_accounts_report_the_reason_codex_refused_a_sign_in() {
    let (temporary, store) = codex_store();
    assert!(
        matches!(run_codex_login(temporary.path(), &store, "refused", None), LoginProgress::Failed(error)
            if error.contains("that sign-in code has expired"))
    );
    assert_eq!(store.read().unwrap().accounts.len(), 1);
}

/// A refused sign-in page is named beside the one expected, without the
/// query it carried, so a moved page is recognised from the refusal alone.
#[test]
fn codex_sign_in_refusals_name_the_page_offered_and_the_page_expected() {
    let (temporary, store) = codex_store();
    assert_eq!(
        run_codex_login(temporary.path(), &store, "moved-page", None),
        LoginProgress::Failed(
            "Codex offered a sign-in page Mutator does not recognise, so it was not shown: \
             got https://auth.example.invalid/device?…, expected https://auth.openai.com/codex/device"
                .to_owned()
        )
    );
}

/// Every writer of this file holds it for one bounded read-modify-write, and
/// the usage poller takes it on its own schedule. Refusing on the overlap
/// failed whatever the person had just pressed.
#[test]
fn codex_account_settings_wait_for_their_holder_instead_of_refusing() {
    let (_temporary, store) = codex_store();
    store
        .register(account(OTHER, 50, 50, now_unix_ms()))
        .unwrap();
    // Takes the lock rather than offering for it, so a holder injected into
    // the offer is waited out rather than mistaken for this test's failure.
    let held = HeldFlock::acquire(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(store.directory.join("settings.lock"))
            .unwrap(),
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::MutatorSettingsWrite,
    )
    .unwrap()
    .expect("a blocking acquisition waits for the account settings");
    let (sender, answers) = crate::events::mpsc::channel();
    let waiting = store.clone();
    let worker = std::thread::spawn(move || {
        let _ = sender.send(waiting.toggle(OTHER).is_ok());
    });
    // A window in which the pause must *not* answer keeps its written length:
    // refusing the lock answered in microseconds.
    assert!(
        answers.recv_timeout(Duration::from_millis(300)).is_err(),
        "a held account lock must be waited for rather than refused"
    );
    held.release().unwrap();
    assert!(
        answers
            .recv_timeout(test_budget(Duration::from_secs(30)))
            .unwrap(),
        "the pause must succeed once the holder is gone"
    );
    worker.join().unwrap();
    assert!(!store_account(&store, OTHER).enabled);
}

#[test]
fn codex_accounts_plus_address_is_a_separate_login() {
    let (temporary, store) = codex_store();
    assert_eq!(
        run_codex_login(temporary.path(), &store, "plus-address", None),
        LoginProgress::Connected
    );
    let registry = store.read().unwrap();
    assert_eq!(registry.accounts.len(), 2);
    assert_eq!(registry.accounts[0].label, "main@example.invalid");
    assert_eq!(registry.accounts[1].label, "main+tag@example.invalid");
    assert_ne!(registry.accounts[0].identity, registry.accounts[1].identity);
    let home = store.profile(&registry.accounts[1].id).unwrap();
    fs::remove_file(home.join("auth.json")).unwrap();
    assert_ne!(
        account_identity(&home, "main@example.invalid"),
        account_identity(&home, "main+tag@example.invalid")
    );
}

/// Verifies Open in CLI launches via /usr/bin/env with only the chosen account's isolation env
/// (Claude profile, Codex state dir/file, or nothing for default Claude unless Mutator was told its
/// state path).
#[test]
fn open_in_cli_names_exactly_the_account_it_was_opened_on() {
    let claude = AccountsStore::at(
        AccountProvider::Claude,
        PathBuf::from("/home/seedtest/.claude"),
    );
    let codex = AccountsStore::at(
        AccountProvider::Codex,
        PathBuf::from("/home/seedtest/.codex"),
    );
    let search = OsStr::new("/home/seedtest/.nvm/versions/node/v22.0.0/bin:/usr/bin:/bin");
    let path = format!("PATH={}", search.to_str().unwrap());
    let claude_bin = "/home/seedtest/.local/bin/claude";
    let codex_bin = "/usr/local/bin/codex";
    let claude_profile =
        format!("CLAUDE_CONFIG_DIR=/home/seedtest/.claude/seeddesk-accounts/{OTHER}");
    let codex_profile = format!("CODEX_HOME=/home/seedtest/.codex/seeddesk-accounts/{OTHER}");

    for (store, account, executable, declared, expected) in [
        (
            &claude,
            OTHER,
            claude_bin,
            false,
            vec![
                "/usr/bin/env",
                claude_profile.as_str(),
                path.as_str(),
                claude_bin,
            ],
        ),
        (
            &claude,
            DEFAULT_ACCOUNT,
            claude_bin,
            false,
            vec!["/usr/bin/env", path.as_str(), claude_bin],
        ),
        (
            &claude,
            DEFAULT_ACCOUNT,
            claude_bin,
            true,
            vec![
                "/usr/bin/env",
                "CLAUDE_CONFIG_DIR=/home/seedtest/.claude",
                path.as_str(),
                claude_bin,
            ],
        ),
        (
            &codex,
            OTHER,
            codex_bin,
            false,
            vec![
                "/usr/bin/env",
                codex_profile.as_str(),
                path.as_str(),
                codex_bin,
                "-c",
                "cli_auth_credentials_store=\"file\"",
            ],
        ),
        (
            &codex,
            DEFAULT_ACCOUNT,
            codex_bin,
            false,
            vec![
                "/usr/bin/env",
                "CODEX_HOME=/home/seedtest/.codex",
                path.as_str(),
                codex_bin,
            ],
        ),
    ] {
        assert_eq!(
            account_cli_command(store, account, Path::new(executable), search, declared).unwrap(),
            expected
        );
    }
    assert!(account_cli_command(
        &claude,
        "../elsewhere",
        Path::new(claude_bin),
        search,
        false
    )
    .is_err());
}

/// Removing the CLI login only takes it off the list: the login itself, and
/// everything in the provider's own state directory, stays exactly as the
/// CLI left it, and a chat can then run only on an account that is added.
#[test]
fn codex_accounts_removing_the_cli_login_leaves_the_login_itself_alone() {
    let (_temporary, store) = codex_store();
    fs::create_dir_all(&store.default_home).unwrap();
    seeddesk_atomic_file::write(store.default_home.join("auth.json"), "{}").unwrap();
    store
        .register(account(OTHER, 10, 90, now_unix_ms()))
        .unwrap();
    store.remove(DEFAULT_ACCOUNT).unwrap();
    assert!(store.default_home.join("auth.json").exists());
    let listed = store.read().unwrap();
    assert!(!listed.lists_default());
    assert_eq!(listed.accounts.len(), 1);
    assert_eq!(
        listed
            .for_conversation(Some(DEFAULT_ACCOUNT), AgentModel::CodexSol, now_unix_ms())
            .map(|account| account.id.as_str()),
        Some(OTHER),
        "a chat that ran on the CLI login continues on an added account"
    );
    store.remove(OTHER).unwrap();
    let empty = store.read().unwrap();
    assert!(empty.accounts.is_empty(), "an empty list is a valid list");
    assert!(empty
        .for_conversation(Some(DEFAULT_ACCOUNT), AgentModel::CodexSol, now_unix_ms())
        .is_none());
    assert!(store.default_home.join("auth.json").exists());
}

#[test]
fn a_chat_names_its_account_only_where_there_are_accounts_to_tell_apart() {
    let now = now_unix_ms();
    let mut listed = ProviderAccounts::new(AccountProvider::Claude.label());
    listed.accounts[0].label = "own@example.invalid".into();
    assert_eq!(
        chat_account_label(AccountProvider::Claude, DEFAULT_ACCOUNT, &listed),
        None,
        "one login has nothing to tell apart"
    );

    let mut work = account(OTHER, 80, 80, now);
    work.name = Some("Work".into());
    listed.accounts.push(work);
    assert_eq!(
        chat_account_label(AccountProvider::Claude, OTHER, &listed).as_deref(),
        Some("Claude account: Work"),
        "the name given in Settings, as the usage row shows it"
    );
    assert_eq!(
        chat_account_label(AccountProvider::Claude, DEFAULT_ACCOUNT, &listed).as_deref(),
        Some("Claude account: own@example.invalid"),
        "an unnamed account is known by its address"
    );

    listed.accounts[1].enabled = false;
    assert_eq!(
        chat_account_label(AccountProvider::Claude, OTHER, &listed).as_deref(),
        Some("Claude account: Work (paused)")
    );
    assert_eq!(
        chat_account_label(AccountProvider::Claude, CHAT, &listed).as_deref(),
        Some("Claude account no longer listed"),
        "a chat still running on a removed account must not borrow another's name"
    );

    // Removing the provider's own login leaves every listed account standing
    // for itself, even a single one.
    listed.accounts.remove(0);
    assert!(listed.names_each_account());
    assert_eq!(
        chat_account_label(AccountProvider::Claude, OTHER, &listed).as_deref(),
        Some("Claude account: Work (paused)")
    );
}

pub fn await_limit_reset(reset: &CodexLimitReset) -> Result<LimitResetOutcome, String> {
    let deadline = test_deadline(Duration::from_secs(30));
    reset
        .await_result(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
        .expect("the limit reset worker did not finish")
}

pub fn spent_limit_resets(home: &Path) -> Vec<String> {
    fs::read_to_string(home.join(SPENT_LIMIT_RESETS))
        .map(|spent| spent.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

#[track_caller]
fn register_codex_profile(
    directory: &Path,
    configure: impl FnOnce(&mut ProviderAccount),
) -> (AccountsStore, PathBuf) {
    let store = AccountsStore::at(AccountProvider::Codex, directory.join("codex"));
    let mut added = ProviderAccount::default_account(AccountProvider::Codex.label());
    added.id = OTHER.into();
    configure(&mut added);
    store.register(added).unwrap();
    let profile = store.profile(OTHER).unwrap();
    fs::create_dir_all(&profile).unwrap();
    (store, profile)
}

fn store_with_an_added_account(directory: &Path) -> (AccountsStore, PathBuf) {
    register_codex_profile(directory, |added| {
        added.label = "other@example.invalid".into();
        added.limit_resets_available = Some(2);
    })
}

#[track_caller]
fn start_limit_reset(
    directory: &Path,
    store: &AccountsStore,
    mode: &str,
    account: &str,
    key: &str,
) -> CodexLimitReset {
    CodexLimitReset::start(
        store.clone(),
        fake_account_server(directory, mode),
        account.into(),
        key.into(),
    )
    .unwrap()
}

/// Every reset here is the provider double's own simulation: no test ever
/// sends a limit reset to a real Codex account.
#[test]
fn a_codex_limit_reset_is_spent_once_per_attempt_and_read_again() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, profile) = store_with_an_added_account(temporary.path());
    let run = |mode: &str, key: &str| {
        await_limit_reset(&start_limit_reset(
            temporary.path(),
            &store,
            mode,
            OTHER,
            key,
        ))
    };

    // A spent reset starts the account's limits over, and the account is
    // read again at once rather than at the poller's next turn.
    assert_eq!(run("reset", "first"), Ok(LimitResetOutcome::Reset));
    assert_eq!(spent_limit_resets(&profile), ["first"]);
    let account = store_account(&store, OTHER);
    assert_eq!(account.limit_resets_available, Some(1));
    assert!(account
        .usage
        .windows
        .iter()
        .all(|window| window.used_percent == 0));

    assert_eq!(
        run("reset", "first"),
        Ok(LimitResetOutcome::AlreadyRedeemed)
    );
    assert_eq!(spent_limit_resets(&profile), ["first"]);

    // An attempt whose answer was lost may still have spent its reset, and
    // repeating it under its own key says which.
    assert!(run("reset-unanswered", "second").is_err());
    assert_eq!(spent_limit_resets(&profile), ["first", "second"]);
    assert_eq!(
        run("reset", "second"),
        Ok(LimitResetOutcome::AlreadyRedeemed)
    );
    assert_eq!(spent_limit_resets(&profile), ["first", "second"]);

    assert_eq!(run("reset", "third"), Ok(LimitResetOutcome::NoCredit));
    assert_eq!(spent_limit_resets(&profile), ["first", "second"]);
    assert_eq!(store_account(&store, OTHER).limit_resets_available, Some(0));
}

#[test]
fn a_codex_limit_reset_with_no_reached_limit_spends_nothing() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, profile) = store_with_an_added_account(temporary.path());
    let reset = start_limit_reset(temporary.path(), &store, "reset-nothing", OTHER, "attempt");
    let outcome = await_limit_reset(&reset).unwrap();
    assert_eq!(outcome, LimitResetOutcome::NothingToReset);
    assert!(spent_limit_resets(&profile).is_empty());
    assert!(outcome.text("Work").contains("no reset was used"));
}

/// Until an account is added, the CLI login is read by the usage poller
/// alone. Spending its reset must not create the account list, which would
/// turn the sidebar into one row per account.
#[test]
fn a_cli_login_limit_reset_leaves_an_unconfigured_store_unconfigured() {
    let (temporary, store) = codex_store();
    let home = store.default_home.clone();
    fs::create_dir(&home).unwrap();
    let reset = start_limit_reset(
        temporary.path(),
        &store,
        "reset",
        DEFAULT_ACCOUNT,
        "attempt",
    );
    assert_eq!(await_limit_reset(&reset), Ok(LimitResetOutcome::Reset));
    assert_eq!(spent_limit_resets(&home), ["attempt"]);
    assert!(!store.is_configured());
}

/// A test build refuses to spend the reset of any profile outside its own
/// temporary directory, whatever executable it was handed.
#[test]
fn a_test_never_spends_the_limit_reset_of_a_profile_it_does_not_own() {
    let temporary = tempfile::tempdir().unwrap();
    let foreign = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-codex-profile");
    assert!(!foreign.starts_with(std::env::temp_dir()));
    let refused = CodexLimitReset::start(
        AccountsStore::at(AccountProvider::Codex, foreign.clone()),
        fake_account_server(temporary.path(), "reset"),
        DEFAULT_ACCOUNT.into(),
        "attempt".into(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        refused.contains("A test may not spend a limit reset"),
        "{refused}"
    );
    assert!(!foreign.exists());
}

#[test]
fn every_name_a_chat_shows_a_model_by_meters_that_model() {
    for model in AgentModel::DURABLE {
        for name in [
            model.id().to_owned(),
            model.short_label().to_owned(),
            model.label().to_owned(),
            model.full_label(),
        ] {
            let window = weekly_window(Some(&name), 100, None);
            assert!(
                seeddesk_workflow::provider_accounts::window_meters_model(&window, model),
                "a window scoped to {name} must meter {}",
                model.full_label()
            );
        }
    }
}

#[test]
fn codex_credit_recovery_requires_an_observed_unavailable_to_available_transition() {
    use seeddesk_workflow::provider_usage::{CodexCapacity, CodexCredits, ProviderCapacity};
    let model = AgentModel::CodexAstra;
    let mut account = ProviderAccount::default_account("Codex");
    let reading = |probe, usable: Option<bool>| AccountReading {
        codex_capacity: Some(CodexCapacity {
            credits: usable.map(|has_credits| CodexCredits {
                has_credits,
                unlimited: false,
            }),
            ..CodexCapacity::default()
        }),
        ..basic_reading(probe, "Codex", None, vec![weekly_window(None, 100, None)])
    };
    account.record(reading(1_000, Some(true)));
    account.failures.insert(model.id().into(), 1_001);
    account.record(reading(62_000, Some(true)));
    assert_eq!(
        account.capacity(model, 62_001),
        ProviderCapacity::Unavailable
    );
    account.record(reading(63_000, None));
    account.record(reading(64_000, Some(true)));
    assert_eq!(
        account.capacity(model, 64_001),
        ProviderCapacity::Unavailable,
        "unknown flags prove no recovery"
    );
    account.record(reading(65_000, Some(false)));
    assert_eq!(
        account.capacity(model, 65_001),
        ProviderCapacity::Unavailable
    );
    account.record(reading(66_000, Some(true)));
    assert_eq!(account.capacity(model, 66_001), ProviderCapacity::Credits);
    account.failures.insert(model.id().into(), 66_002);
    account.record(reading(130_000, Some(true)));
    assert_eq!(
        account.capacity(model, 130_001),
        ProviderCapacity::Unavailable,
        "a new real refusal starts a new fence"
    );
}

fn blue_access(models: &[&str], now: u64) -> seeddesk_workflow::provider_accounts::ModelAccess {
    seeddesk_workflow::provider_accounts::ModelAccess {
        read_unix_ms: now,
        models: models
            .iter()
            .map(|model| ((*model).to_owned(), Some(vec!["daybreakBlue".into()])))
            .collect(),
        error: None,
    }
}

#[test]
fn model_access_precedes_priority_and_the_previous_login_only_with_current_evidence() {
    let now = 5_000;
    let model = AgentModel::CodexSol;
    let mut first = account(DEFAULT_ACCOUNT, 100, 100, now);
    first.priority = true;
    first.model_access = Some(blue_access(&[AgentModel::CodexAstra.id()], now));
    let mut second = account(OTHER, 30, 30, now);
    second.model_access = Some(blue_access(&[model.id()], now));
    let mut listed = codex_accounts(vec![first, second]);
    let chosen = |list: &ProviderAccounts, now| {
        list.for_conversation(Some(DEFAULT_ACCOUNT), model, now)
            .map(|a| a.id.clone())
    };
    assert_eq!(listed.select(model, now).unwrap().id, OTHER);
    assert_eq!(chosen(&listed, now).as_deref(), Some(OTHER));
    listed.accounts[1].enabled = false;
    assert_eq!(chosen(&listed, now), None);
    assert_eq!(
        chosen(&listed, now + USAGE_STALE_AFTER_MS + 1).as_deref(),
        Some(DEFAULT_ACCOUNT)
    );
    listed.accounts[0].model_access.as_mut().unwrap().error = Some("offline".into());
    assert_eq!(chosen(&listed, now).as_deref(), Some(DEFAULT_ACCOUNT));
    listed.accounts[0].model_access = Some(blue_access(&[], now));
    assert_eq!(chosen(&listed, now).as_deref(), Some(DEFAULT_ACCOUNT));
}

#[test]
fn model_refusal_can_move_a_chat_to_an_unmeasured_login_when_quota_alone_cannot() {
    let now = 5_000;
    let model = AgentModel::CodexSol;
    let mut unmeasured = ProviderAccount::default_account("Codex");
    unmeasured.id = OTHER.into();
    let mut listed = codex_accounts(vec![
        account(DEFAULT_ACCOUNT, 0, 0, now),
        account(CHAT, 0, 0, now),
        unmeasured,
    ]);
    let resume = |list: &ProviderAccounts| {
        list.for_conversation(Some(CHAT), model, now)
            .unwrap()
            .id
            .clone()
    };
    assert_eq!(resume(&listed), CHAT);
    listed.accounts[1]
        .model_refusals
        .insert(model.context_key().into(), now);
    assert_eq!(resume(&listed), OTHER);
}

#[test]
fn model_refusals_survive_ordinary_refreshes_and_clear_when_access_returns() {
    let (_temporary, store) = codex_store();
    let model = AgentModel::CodexAstra;
    let blue = AgentModel::CodexAstraBlue;
    assert_eq!(blue.id(), model.id());
    let refresh = |time, ids: &[&str]| {
        let mut reading = basic_reading(
            time,
            "first",
            Some("first"),
            vec![weekly_window(None, 0, None)],
        );
        reading.model_access = Some(blue_access(ids, time));
        store.record_reading(DEFAULT_ACCOUNT, Ok(reading)).unwrap();
    };
    let first = || store.read().unwrap().accounts.remove(0);
    refresh(1, &[model.id()]);
    store.note_model_refusal(&first(), model, 2).unwrap();
    assert!(!first().admits_model(model, 2));
    assert!(first().admits_model(blue, 2));
    refresh(3, &[model.id()]);
    assert!(!first().admits_model(model, 3));
    refresh(4, &[]);
    refresh(5, &[model.id()]);
    assert!(!first().admits_model(model, 5));
    refresh(6, &[AgentModel::CodexSol.id()]);
    assert!(!first().admits_model(model, 6));
    refresh(7, &[model.id()]);
    assert!(first().admits_model(model, 7));
}

#[test]
fn daybreak_accounts_never_fall_back_to_an_ineligible_login() {
    let now = 1_000;
    let model = AgentModel::CodexSol6Blue;
    let mut ordinary = account(DEFAULT_ACCOUNT, 100, 100, now);
    ordinary.priority = true;
    let mut blue = account(OTHER, 25, 30, now);
    blue.model_access = Some(blue_access(&[model.id()], now));
    let mut registry = ProviderAccounts::new("Codex");
    registry.accounts = vec![ordinary, blue];
    assert_eq!(registry.select(model, now).unwrap().id, OTHER);
    assert_eq!(
        registry
            .for_conversation(Some(DEFAULT_ACCOUNT), model, now)
            .unwrap()
            .id,
        OTHER
    );
    registry.accounts[1]
        .usage
        .windows
        .iter_mut()
        .for_each(|window| window.used_percent = 100);
    assert!(registry.select(model, now).is_none());
    assert_eq!(
        registry
            .for_conversation(Some(OTHER), model, now)
            .unwrap()
            .id,
        OTHER
    );
    registry.accounts[1].model_access.as_mut().unwrap().error = Some("offline".into());
    assert!(registry.for_conversation(Some(OTHER), model, now).is_none());
    assert_eq!(
        registry.select(AgentModel::CodexAstra, now).unwrap().id,
        DEFAULT_ACCOUNT
    );
}

#[test]
fn daybreak_uses_the_underlying_models_scoped_quota() {
    let now = 1_000;
    let mut blue = account(OTHER, 100, 100, now);
    let model = AgentModel::CodexAstraBlue;
    blue.model_access = Some(blue_access(&[model.id()], now));
    blue.usage
        .windows
        .push(weekly_window(Some("Astra"), 100, None));
    assert!(blue.is_exhausted(model, now));
}

#[test]
fn daybreak_model_discovery_preserves_unknown_and_rejects_malformed_access() {
    let mut models = std::collections::BTreeMap::new();
    let page = serde_json::json!({"data": [
        {"model": "gpt-6-sol", "availableAccessPrograms": {"cyber": ["standard", "daybreakBlue"]}},
        {"model": "gpt-6-astra", "availableAccessPrograms": null}
    ], "nextCursor": "next"});
    assert_eq!(
        read_codex_model_access_page(&page, &mut models)
            .unwrap()
            .as_deref(),
        Some("next")
    );
    let mut access = seeddesk_workflow::provider_accounts::ModelAccess {
        read_unix_ms: 1_000,
        models,
        error: None,
    };
    assert!(access.supports("gpt-6-sol", "daybreakBlue", 1_000));
    assert!(!access.supports("gpt-6-astra", "daybreakBlue", 1_000));
    assert_eq!(access.security_access(1_000), SecurityAccess::Available);
    access.models.remove("gpt-6-sol");
    assert_eq!(access.security_access(1_000), SecurityAccess::Unknown);
    let malformed = serde_json::json!({"data": [{"model":"gpt-6-astra", "availableAccessPrograms":{"cyber":true}}]});
    assert!(read_codex_model_access_page(&malformed, &mut access.models).is_err());
    access
        .models
        .insert("gpt-6-astra".into(), Some(vec!["standard".into()]));
    assert_eq!(access.security_access(1_000), SecurityAccess::Unavailable);
    assert_eq!(
        access.security_access(1_001 + USAGE_STALE_AFTER_MS),
        SecurityAccess::Stale
    );
}

#[test]
fn daybreak_new_chats_choose_the_strongest_confirmed_concrete_model() {
    let now = 1_000;
    let mut blue = account(OTHER, 0, 0, now);
    blue.model_access = Some(blue_access(&[AgentModel::CodexSol6Blue.id()], now));
    let mut accounts = ProviderAccounts::new("Codex");
    accounts.accounts.push(blue);
    assert_eq!(
        best_security_model(&accounts, now),
        Some(AgentModel::CodexSol6Blue)
    );
    accounts.accounts[1].model_access = Some(blue_access(
        &[
            AgentModel::CodexSol61Blue.id(),
            AgentModel::CodexAstraBlue.id(),
        ],
        now,
    ));
    assert_eq!(
        best_security_model(&accounts, now),
        Some(AgentModel::CodexAstraBlue)
    );
    accounts.accounts[1].enabled = false;
    assert!(best_security_model(&accounts, now).is_none());
    accounts.accounts[1].enabled = true;
    assert!(best_security_model(&accounts, now + USAGE_STALE_AFTER_MS + 1).is_none());
}

/// A Mythos chat is placed only on a Claude account marked as having Mythos:
/// not on an account with priority and more allowance, and not once the
/// marked account is used up, switched off or signed out.
#[test]
fn mythos_accounts_never_fall_back_to_an_account_without_it() {
    let now = 1_000;
    let model = AgentModel::ClaudeMythos52;
    let mut ordinary = account(DEFAULT_ACCOUNT, 100, 100, now);
    ordinary.priority = true;
    let mut mythos = account(OTHER, 25, 30, now);
    mythos.mythos = true;
    let mut registry = ProviderAccounts::new("Claude");
    registry.accounts = vec![ordinary, mythos];
    assert_eq!(best_security_model(&registry, now), Some(model));
    assert_eq!(registry.select(model, now).unwrap().id, OTHER);
    let resumed = |registry: &ProviderAccounts, previous| {
        registry
            .for_conversation(Some(previous), model, now)
            .map(|account| account.id.clone())
    };
    assert_eq!(resumed(&registry, DEFAULT_ACCOUNT).as_deref(), Some(OTHER));
    registry.accounts[1]
        .usage
        .windows
        .iter_mut()
        .for_each(|window| window.used_percent = 100);
    assert!(registry.select(model, now).is_none());
    assert_eq!(
        resumed(&registry, OTHER).as_deref(),
        Some(OTHER),
        "a used up marked account is waited for"
    );
    // However old the account's reading is, the mark stands.
    assert_eq!(
        best_security_model(&registry, now + USAGE_STALE_AFTER_MS + 1),
        Some(model)
    );
    for lapse in [
        (|account: &mut ProviderAccount| account.mythos = false) as fn(&mut ProviderAccount),
        |account| account.signed_out = Some(1),
        |account| account.enabled = false,
    ] {
        let mut lapsed = registry.clone();
        lapse(&mut lapsed.accounts[1]);
        assert_eq!(resumed(&lapsed, OTHER), None);
        assert_eq!(best_security_model(&lapsed, now), None);
    }
    assert_eq!(
        registry.select(AgentModel::ClaudeOpus, now).unwrap().id,
        DEFAULT_ACCOUNT,
        "ordinary models still use every account"
    );
}

/// The mark is kept with its account across readings and absent from lists
/// without it, belongs to the account signed in when it was given, and no
/// provider but Claude has it.
#[test]
fn the_mythos_mark_is_kept_with_the_account_it_was_given_to() {
    let temporary = tempfile::tempdir().unwrap();
    let store = AccountsStore::at(AccountProvider::Claude, temporary.path().join("home"));
    let mut other = account(OTHER, 10, 90, now_unix_ms());
    other.identity = None;
    store.register(other).unwrap();
    let saved = || fs::read_to_string(store.directory.join("accounts.json")).unwrap();
    assert!(!saved().contains("mythos"));
    store.toggle_mythos(OTHER).unwrap();
    let read = |identity: &str| {
        store
            .record_reading(
                OTHER,
                Ok(basic_reading(
                    now_unix_ms(),
                    "other@example.invalid",
                    Some(identity),
                    Vec::new(),
                )),
            )
            .unwrap();
        store_account(&store, OTHER).mythos
    };
    assert!(read("first"), "learning who is signed in keeps the mark");
    assert!(read("first"));
    assert!(!read("another"), "another account was never marked");
    assert!(!saved().contains("mythos"));
    for provider in [AccountProvider::Codex, AccountProvider::Gemini] {
        let store = AccountsStore::at(provider, temporary.path().join(provider.label()));
        assert!(store.toggle_mythos(DEFAULT_ACCOUNT).is_err());
    }
}

fn store_with_the_cli_account_added(directory: &Path, label: &str) -> (AccountsStore, PathBuf) {
    let (store, profile) = register_codex_profile(directory, |added| {
        added.label = label.into();
        added.name = Some("Daybreak".into());
        added.priority = true;
        added.signed_out = Some(1);
    });
    seeddesk_atomic_file::write(
        profile.join("auth.json"),
        b"the added account's own sign-in",
    )
    .unwrap();
    (store, profile)
}

/// Use CLI login puts the CLI login in the added account's place when the
/// CLI login is off the list: same position, name and priority, and no copy
/// of the added account's own sign-in is left behind.
#[test]
fn an_added_codex_account_using_the_cli_login_is_replaced_by_it() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, profile) =
        store_with_the_cli_account_added(temporary.path(), "default@example.invalid");
    store.remove(DEFAULT_ACCOUNT).unwrap();
    let mut later = ProviderAccount::default_account(AccountProvider::Codex.label());
    later.id = SORTS_LAST.into();
    later.label = "later@example.invalid".into();
    store.register(later).unwrap();
    let executable = fake_account_server(temporary.path(), "cli-login");

    crate::use_cli_login(&store, &executable, OTHER, None).unwrap();

    let accounts = store.read().unwrap();
    assert_eq!(
        accounts
            .accounts
            .iter()
            .map(|account| account.id.as_str())
            .collect::<Vec<_>>(),
        [DEFAULT_ACCOUNT, SORTS_LAST],
        "the CLI login stands where the added account stood"
    );
    let cli = &accounts.accounts[0];
    assert_eq!(cli.label, "default@example.invalid");
    assert_eq!(cli.name.as_deref(), Some("Daybreak"));
    assert!(cli.priority && cli.enabled);
    assert!(cli.signed_out.is_none());
    assert!(cli.identity.is_some());
    assert!(!profile.exists(), "the added account's sign-in is deleted");
}

/// A listed CLI login of the same account takes over: the added account is
/// removed, and the CLI login is enabled and inherits its priority.
#[test]
fn an_added_codex_account_using_a_listed_cli_login_leaves_it_in_charge() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, profile) =
        store_with_the_cli_account_added(temporary.path(), "default@example.invalid");
    store.toggle(DEFAULT_ACCOUNT).unwrap();
    let executable = fake_account_server(temporary.path(), "cli-login");

    crate::use_cli_login(&store, &executable, OTHER, None).unwrap();

    let accounts = store.read().unwrap();
    assert_eq!(accounts.accounts.len(), 1);
    let cli = &accounts.accounts[0];
    assert_eq!(cli.id, DEFAULT_ACCOUNT);
    assert_eq!(cli.label, "default@example.invalid");
    assert!(cli.enabled && cli.priority);
    assert!(!profile.exists());
}

/// A CLI signed in to another account is refused, naming both, and the
/// added account keeps its listing and its own sign-in.
#[test]
fn an_added_codex_account_refuses_a_cli_login_of_another_account() {
    let temporary = tempfile::tempdir().unwrap();
    let (store, profile) =
        store_with_the_cli_account_added(temporary.path(), "work@example.invalid");
    let before = store.read().unwrap();
    let executable = fake_account_server(temporary.path(), "cli-login");

    let refused = crate::use_cli_login(&store, &executable, OTHER, None)
        .unwrap_err()
        .to_string();

    assert!(
        refused.contains("The Codex CLI is signed in as default@example.invalid, not Daybreak"),
        "{refused}"
    );
    assert!(
        refused.contains("Run codex login in a terminal"),
        "{refused}"
    );
    assert_eq!(store.read().unwrap(), before);
    assert_eq!(
        fs::read(profile.join("auth.json")).unwrap(),
        b"the added account's own sign-in"
    );
}
