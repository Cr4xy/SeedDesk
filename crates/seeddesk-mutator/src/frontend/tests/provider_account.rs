use super::*;
use crate::frontend::headless::HeadlessMutator;

const CHAT: &str = "0123456789abcdef0123456789abcdef";
const WORK: &str = "33333333333333333333333333333333";

fn snapshot(window: &mut HeadlessMutator, index: usize, account: Option<ChatHostAccountWire>) {
    probe_and_answer_snapshot(window, index, "answer", |snapshot| {
        snapshot.status = "ready".to_owned();
        snapshot.provider_account = account;
    });
}

fn account_action_area_of(
    window: &HeadlessMutator,
    provider: AccountProvider,
    action: AccountAction,
) -> Area {
    crate::account_action_area(
        &window.mutator.font,
        window.mutator.sidebar_width,
        i32::try_from(window.mutator.width).unwrap(),
        window.mutator.settings_page_top(),
        &window.mutator.settings,
        provider,
        action,
    )
}

fn header(window: &HeadlessMutator, index: usize) -> Option<String> {
    header_account_label(&window.mutator.chats[index], &window.mutator.settings)
}

#[test]
fn the_header_names_the_account_its_host_says_the_chat_runs_on() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let index = window.store_chat(CHAT);
    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;
    window.mutator.active_chat = Some(index);
    let mut listed = ProviderAccounts::new(AccountProvider::Claude.label());
    listed.accounts[0].label = "own@example.invalid".into();
    let mut work = listed.accounts[0].clone();
    work.id = WORK.into();
    work.label = "work@example.invalid".into();
    listed.accounts.push(work);
    window.mutator.settings.accounts.claude.accounts = listed;

    snapshot(
        &mut window,
        index,
        Some(ChatHostAccountWire {
            backend: Backend::Claude,
            account: WORK.to_owned(),
        }),
    );
    assert_eq!(
        header(&window, index).as_deref(),
        Some("Claude account: work@example.invalid")
    );
    window.draw();

    // A name given in Settings reaches the header from the window's own
    // list, with nothing asked of the host.
    window.mutator.settings.accounts.claude.accounts.accounts[1].name = Some("Work".into());
    assert_eq!(
        header(&window, index).as_deref(),
        Some("Claude account: Work")
    );

    snapshot(&mut window, index, None);
    assert_eq!(header(&window, index), None);
}

#[test]
fn an_account_moved_down_in_settings_is_saved_and_listed_in_its_new_place() {
    seeddesk_test_seal::seal_test!();
    const LATER: &str = "44444444444444444444444444444444";
    let provider = AccountProvider::Codex;
    let store = AccountsStore::discover(provider).unwrap();
    for (id, address) in [
        (WORK, "work@example.invalid"),
        (LATER, "later@example.invalid"),
    ] {
        let mut added = ProviderAccounts::new(provider.label()).accounts.remove(0);
        added.id = id.into();
        added.label = address.into();
        added.identity = Some(id.into());
        store.register(added).unwrap();
    }
    let order = |accounts: &ProviderAccounts| {
        accounts
            .accounts
            .iter()
            .map(|account| account.id.clone())
            .collect::<Vec<_>>()
    };

    let mut window = HeadlessMutator::open();
    window.focus();
    window.mutator.select_settings();
    window.mutator.select_settings_page(SettingsPage::Providers);
    window.click_area(account_action_area_of(
        &window,
        provider,
        AccountAction::Manage,
    ));
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.accounts_open, Some(provider));
    assert_eq!(
        order(&window.mutator.settings.accounts.codex.accounts),
        [DEFAULT_ACCOUNT, WORK, LATER]
    );

    window.click_area(account_action_area_of(
        &window,
        provider,
        AccountAction::MoveDown(1),
    ));
    window.settle_filesystem();
    assert_eq!(
        order(&store.read().unwrap()),
        [DEFAULT_ACCOUNT, LATER, WORK]
    );
    assert_eq!(
        order(&window.mutator.settings.accounts.codex.accounts),
        [DEFAULT_ACCOUNT, LATER, WORK]
    );
    assert!(window.mutator.settings.error.is_none());
    window.draw();
}

#[test]
fn marking_a_claude_account_in_settings_offers_mythos_and_badges_its_usage_row() {
    seeddesk_test_seal::seal_test!();
    let provider = AccountProvider::Claude;
    let store = AccountsStore::discover(provider).unwrap();
    let mut main = ProviderAccounts::new(provider.label()).accounts.remove(0);
    main.id = WORK.into();
    main.label = "main@example.invalid".into();
    main.name = Some("Main".into());
    main.identity = Some(WORK.into());
    store.register(main).unwrap();

    let mut window = HeadlessMutator::open();
    window.mutator.usage_polling = UsagePolling::Stopped;
    window
        .mutator
        .settings_store
        .set_provider_enabled(Backend::Claude, true)
        .unwrap();
    // The window reads the accounts and Settings again at its next usage
    // refresh, which the manual clock never reaches by itself.
    let refresh = |window: &mut HeadlessMutator| {
        window.mutator.readiness.usage = true;
        window.mutator.next_usage_refresh = seeddesk_core::clock::behaviour();
        window.mutator.poll_usage();
        window.settle_filesystem();
    };
    refresh(&mut window);
    window.focus();
    window.mutator.select_settings();
    window.mutator.select_settings_page(SettingsPage::Providers);
    let mythos = AgentModel::ClaudeMythos52;
    let badges = |window: &HeadlessMutator| {
        window
            .mutator
            .usage
            .iter()
            .filter_map(|row| {
                crate::SecurityBadge::of(row.security.as_ref())
                    .map(|badge| (row.heading(), badge.label()))
            })
            .collect::<Vec<_>>()
    };
    window.click_area(account_action_area_of(
        &window,
        provider,
        AccountAction::Manage,
    ));
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.accounts_open, Some(provider));
    for marked in [true, false] {
        window.click_area(account_action_area_of(
            &window,
            provider,
            AccountAction::Mythos(1),
        ));
        window.settle_filesystem();
        assert!(window.mutator.settings.error.is_none());
        let saved = store.read().unwrap();
        assert_eq!(saved.account(WORK).unwrap().mythos, marked);
        assert!(!saved.account(DEFAULT_ACCOUNT).unwrap().mythos);
        // The change itself is reason enough to bring the rows up to it.
        window.mutator.poll_usage();
        window.settle_filesystem();
        window.draw();
        if marked {
            window.keep_frame("claude-account-marked-as-having-mythos");
        }
        let shown = badges(&window);
        assert_eq!(shown.len(), usize::from(marked), "{shown:?}");
        assert!(shown
            .iter()
            .all(|(heading, badge)| heading.contains("Main") && *badge == "Mythos"));
        window.click_area(new_chat_button_area(window.mutator.sidebar_width));
        window.settle_filesystem();
        assert!(window.mutator.picker.is_some());
        assert_eq!(
            window
                .mutator
                .picker_grid()
                .choices()
                .any(|choice| choice == PickerChoice::Single(mythos)),
            marked
        );
        window.press_key(Keysym::Escape, None);
        window.mutator.select_settings();
        window.mutator.select_settings_page(SettingsPage::Providers);
        if window.mutator.settings.accounts_open.is_none() {
            window.click_area(account_action_area_of(
                &window,
                provider,
                AccountAction::Manage,
            ));
            window.settle_filesystem();
        }
    }
}

fn await_limit_reset(window: &mut HeadlessMutator) {
    let deadline = crate::tests_prelude::test_deadline(std::time::Duration::from_secs(30));
    while let Some(reset) = window.mutator.settings.accounts.codex.limit_reset.as_ref() {
        assert!(
            reset.await_finished(&|| seeddesk_test_seal::hang_guard::remaining(deadline)),
            "the window never took the limit reset's answer"
        );
        window.mutator.poll_provider_setup();
    }
    window.settle_filesystem();
}

/// Tests two-press confirmation, spending a banked reset via the provider double (pointed at this
/// test's own profile), and retrying an unanswered attempt under the same idempotency key.
#[test]
fn a_banked_codex_reset_is_used_from_its_account_row_once_confirmed() {
    seeddesk_test_seal::seal_test!();
    use crate::accounts::tests::{fake_account_server, SPENT_LIMIT_RESETS};
    let codex = AccountProvider::Codex;
    let use_reset = AccountAction::UseLimitReset(0);
    let temporary = tempfile::tempdir().unwrap();
    let home = AccountsStore::discover(codex).unwrap().default_home;
    std::fs::create_dir_all(&home).unwrap();
    let spent = home.join(SPENT_LIMIT_RESETS);
    let _ = std::fs::remove_file(&spent);
    let spent_keys = || {
        std::fs::read_to_string(&spent)
            .map(|keys| keys.lines().map(str::to_owned).collect::<Vec<_>>())
            .unwrap_or_default()
    };

    let mut window = HeadlessMutator::open();
    window.mutator.executables.codex = fake_account_server(temporary.path(), "reset-unanswered");
    window.mutator.settings.accounts_open = Some(codex);
    window.mutator.settings.accounts.codex.cli_limit_resets = Some(2);

    window.mutator.account_action(codex, use_reset);
    let panel = &window.mutator.settings.accounts.codex;
    assert_eq!(panel.resetting.as_deref(), Some(DEFAULT_ACCOUNT));
    assert!(panel.limit_reset.is_none());
    window.mutator.cancel_account_removal();
    assert!(window.mutator.settings.accounts.codex.resetting.is_none());
    window.mutator.account_action(codex, use_reset);
    window.mutator.account_action(codex, AccountAction::Copy);
    assert!(window.mutator.settings.accounts.codex.resetting.is_none());
    window.mutator.account_action(codex, use_reset);
    assert!(window.mutator.settings.accounts.codex.limit_reset.is_none());
    assert!(
        spent_keys().is_empty(),
        "no reset is used before confirming"
    );
    window.mutator.cancel_account_removal();

    // Confirmed, the reset is spent, but its answer is lost: the row says the
    // outcome is unknown and keeps the attempt for a retry.
    window.mutator.account_action(codex, use_reset);
    window.mutator.account_action(codex, use_reset);
    window.settle_filesystem();
    let key = window
        .mutator
        .settings
        .accounts
        .codex
        .limit_reset
        .as_ref()
        .expect("the confirming press starts the reset")
        .key
        .clone();
    await_limit_reset(&mut window);
    assert_eq!(spent_keys(), std::slice::from_ref(&key));
    let panel = &window.mutator.settings.accounts.codex;
    let note = panel.reset_note.as_ref().unwrap();
    assert!(note.failed && note.account == DEFAULT_ACCOUNT, "{note:?}");
    assert!(note.text.contains("did not confirm"), "{}", note.text);
    assert_eq!(
        panel.unanswered_reset,
        Some((DEFAULT_ACCOUNT.to_owned(), key.clone()))
    );

    // The retry repeats that attempt, so Codex reports the reset it already
    // spent instead of spending a second one.
    window.mutator.executables.codex = fake_account_server(temporary.path(), "reset");
    window.mutator.account_action(codex, use_reset);
    window.mutator.account_action(codex, use_reset);
    window.settle_filesystem();
    assert_eq!(
        window
            .mutator
            .settings
            .accounts
            .codex
            .limit_reset
            .as_ref()
            .unwrap()
            .key,
        key
    );
    await_limit_reset(&mut window);
    assert_eq!(spent_keys(), [key]);
    let panel = &window.mutator.settings.accounts.codex;
    let note = panel.reset_note.as_ref().unwrap();
    assert!(
        !note.failed && note.text.contains("Used a reset"),
        "{note:?}"
    );
    assert!(panel.unanswered_reset.is_none());

    window.mutator.account_action(codex, use_reset);
    window.mutator.account_action(codex, use_reset);
    window.settle_filesystem();
    await_limit_reset(&mut window);
    let keys = spent_keys();
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
    assert!(!AccountsStore::discover(codex).unwrap().is_configured());
    std::fs::remove_file(&spent).unwrap();
}

#[test]
fn codex_add_is_greyed_out_and_its_reasons_open_in_the_browser() {
    seeddesk_test_seal::seal_test!();
    let provider = AccountProvider::Codex;
    let mut window = HeadlessMutator::open();
    window.focus();
    window.mutator.select_settings();
    window.mutator.select_settings_page(SettingsPage::Providers);
    let width = i32::try_from(window.mutator.width).unwrap();
    let height = i32::try_from(window.mutator.height).unwrap();
    let top = window.mutator.settings_page_top();
    window.click_area(account_action_area_of(
        &window,
        provider,
        AccountAction::Manage,
    ));
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.accounts_open, Some(provider));
    let listed = &window.mutator.settings.accounts.codex.accounts.accounts;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, DEFAULT_ACCOUNT);

    let add = account_action_area_of(&window, provider, AccountAction::Add);
    let answer = window.inspect_widget(middle(add));
    let payload = answer.payload.expect("the greyed-out control is described");
    let control = payload.nodes.last().unwrap();
    assert_eq!(control.label, "Add account");
    assert_eq!(control.role, "button");
    assert!(!control.interactive, "a greyed-out control cannot act");

    window.click_area(add);
    window.settle_filesystem();
    let panel = &window.mutator.settings.accounts.codex;
    assert!(panel.login.is_none(), "no sign-in starts");
    assert!(panel.login_progress.is_none());
    assert!(window.mutator.settings.error.is_none());
    window.keep_frame("codex-add-greyed-out");

    let links = crate::provider_page_links(
        &window.mutator.font,
        window.mutator.sidebar_width,
        width,
        height,
        top,
        &window.mutator.settings,
    );
    let first = links
        .first()
        .expect("the Terms of Use link is shown")
        .clone();
    let last = links
        .last()
        .expect("the Sign in with ChatGPT Terms link is shown")
        .clone();
    assert!(
        first.area.x > add.x + add.width && first.area.y < add.y + add.height + first.area.height,
        "the explanation stands beside the control: {first:?} beside {add:?}"
    );
    let link_answer = window.inspect_widget(middle(first.area));
    let link_node = link_answer.payload.unwrap().nodes.pop().unwrap();
    assert_eq!(link_node.label, "Terms of Use");
    assert_eq!(link_node.role, "link");
    assert!(link_node.interactive);

    crate::frontend::auxiliary::OPENED_WEB_ADDRESSES.with(|opened| opened.borrow_mut().clear());
    window.click_area(first.area);
    window.click_area(last.area);
    let opened =
        crate::frontend::auxiliary::OPENED_WEB_ADDRESSES.with(|opened| opened.borrow().clone());
    assert_eq!(
        opened
            .iter()
            .map(|opened| opened.address.as_str())
            .collect::<Vec<_>>(),
        [
            "https://openai.com/policies/terms-of-use/#using-our-services",
            "https://openai.com/policies/sign-in-with-chatgpt-terms/",
        ]
    );
    // The browser is usually running already; each click hands it the token
    // the desk issued for that click, so its window comes forward.
    let issued = window.issued_activation_tokens();
    let issued = &issued[issued
        .len()
        .checked_sub(2)
        .expect("each click asked for a token")..];
    for (opened, issued) in opened.iter().zip(issued) {
        assert_eq!(
            opened.activation_token.as_deref(),
            Some(issued.token.as_str())
        );
        assert_eq!(issued.app_id, None, "the machine chooses the browser");
    }
    assert!(window.mutator.settings.error.is_none());
    assert!(window.mutator.settings.accounts.codex.login.is_none());
}

fn manual_account_names() -> (
    HeadlessMutator,
    super::super::filesystem::FilesystemExecutor,
    AccountsStore,
) {
    let provider = AccountProvider::Claude;
    let store = AccountsStore::discover(provider).unwrap();
    let mut added = ProviderAccount::default_account(provider.label());
    added.id = WORK.to_owned();
    added.label = "work@example.invalid".to_owned();
    added.identity = Some(WORK.to_owned());
    store.register(added).unwrap();
    let mut window = HeadlessMutator::open();
    window.focus();
    window.mutator.select_settings();
    window.mutator.select_settings_page(SettingsPage::Providers);
    window.settle_filesystem();
    window.mutator.settings.accounts_open = Some(provider);
    window
        .mutator
        .settings
        .accounts
        .claude
        .adopt_accounts(store.read().unwrap());
    window.settle_filesystem();
    let executor = window.take_disk_queue();
    window.mutator.begin_account_rename(provider, 0);
    window.mutator.insert_account_name("personal label");
    (window, executor, store)
}

#[test]
fn account_rename_admission_refusal_keeps_both_rows_open() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _executor, _store) = manual_account_names();
    fill_filesystem_queue(&mut window, "full");
    window
        .mutator
        .account_action(AccountProvider::Claude, AccountAction::Rename(1));
    let panel = &window.mutator.settings.accounts.claude;
    assert_eq!(
        panel.renames[DEFAULT_ACCOUNT].editor.text(),
        "personal label"
    );
    assert!(matches!(
        panel.renames[DEFAULT_ACCOUNT].state,
        AccountRenameState::Failed(_)
    ));
    assert_eq!(panel.focused_rename.as_deref(), Some(WORK));
    assert!(
        crate::account_being_renamed(&window.mutator.settings, AccountProvider::Claude, 0)
            .is_some()
    );
    assert!(
        crate::account_being_renamed(&window.mutator.settings, AccountProvider::Claude, 1)
            .is_some()
    );
    assert!(window
        .mutator
        .settings
        .error
        .as_deref()
        .unwrap()
        .contains("Could not store the name for"));
}

#[test]
fn a_failed_account_save_survives_switching_rows_and_retry_clears_only_that_row() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor, store) = manual_account_names();
    window
        .mutator
        .account_action(AccountProvider::Claude, AccountAction::Rename(1));
    window.mutator.insert_account_name("work label");
    let path = store.default_home.join("seeddesk-accounts/accounts.json");
    let saved = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    step_disk(&mut window, &executor);
    assert_eq!(
        window.mutator.settings.accounts.claude.renames[DEFAULT_ACCOUNT]
            .editor
            .text(),
        "personal label"
    );
    assert_eq!(
        window.mutator.settings.accounts.claude.renames[WORK]
            .editor
            .text(),
        "work label"
    );
    assert_eq!(
        window
            .mutator
            .settings
            .accounts
            .claude
            .focused_rename
            .as_deref(),
        Some(WORK)
    );
    fs::remove_dir(&path).unwrap();
    seeddesk_atomic_file::write(&path, saved).unwrap();
    window
        .mutator
        .account_action(AccountProvider::Claude, AccountAction::Rename(0));
    // B is committed first, then the pressed A row. Hold B's completion.
    let work = executor.execute_next().unwrap();
    step_disk(&mut window, &executor);
    assert!(!window
        .mutator
        .settings
        .accounts
        .claude
        .renames
        .contains_key(DEFAULT_ACCOUNT));
    assert_eq!(
        window.mutator.settings.accounts.claude.renames[WORK]
            .editor
            .text(),
        "work label"
    );
    executor.deliver(work);
    window.mutator.poll_filesystem();
    assert!(window.mutator.settings.accounts.claude.renames.is_empty());
    assert!(window
        .mutator
        .settings
        .error
        .as_deref()
        .is_none_or(|text| !text.contains("Could not store the name for")));
    assert!(window
        .mutator
        .notice
        .as_deref()
        .is_none_or(|text| !text.contains("Could not store the name for")));
    assert_eq!(
        store
            .read()
            .unwrap()
            .account(DEFAULT_ACCOUNT)
            .unwrap()
            .name
            .as_deref(),
        Some("personal label")
    );
}

#[test]
fn account_name_drafts_survive_settings_reopen_without_recovering_focus() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor, _) = manual_account_names();
    window.mutator.leave_settings();
    window.mutator.select_settings();
    assert_eq!(
        window.mutator.settings.accounts.claude.renames[DEFAULT_ACCOUNT]
            .editor
            .text(),
        "personal label"
    );
    assert!(window
        .mutator
        .settings
        .accounts
        .claude
        .focused_rename
        .is_none());
    step_disk(&mut window, &executor);
    assert!(window
        .mutator
        .settings
        .accounts
        .claude
        .focused_rename
        .is_none());
    assert!(window.mutator.settings.accounts.claude.renames.is_empty());
}

#[test]
fn an_older_account_save_cannot_clear_a_newer_edit_or_another_focused_row() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor, _) = manual_account_names();
    window.mutator.commit_account_rename().unwrap();
    let older = executor.execute_next().unwrap();
    window.mutator.insert_account_name(" newer");
    window
        .mutator
        .account_action(AccountProvider::Claude, AccountAction::Rename(1));
    executor.deliver(older);
    window.mutator.poll_filesystem();
    let panel = &window.mutator.settings.accounts.claude;
    assert_eq!(
        panel.renames[DEFAULT_ACCOUNT].editor.text(),
        "personal label newer"
    );
    assert_eq!(panel.focused_rename.as_deref(), Some(WORK));
}

#[test]
fn a_cancelled_account_draft_is_not_cleared_or_recreated_by_its_old_completion() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor, _) = manual_account_names();
    window.mutator.commit_account_rename().unwrap();
    let older = executor.execute_next().unwrap();
    window.mutator.cancel_account_rename();
    window
        .mutator
        .begin_account_rename(AccountProvider::Claude, 0);
    window.mutator.insert_account_name("personal label");
    executor.deliver(older);
    window.mutator.poll_filesystem();
    assert_eq!(
        window.mutator.settings.accounts.claude.renames[DEFAULT_ACCOUNT]
            .editor
            .text(),
        "personal label"
    );
    window.mutator.cancel_account_rename();
    assert!(window.mutator.settings.accounts.claude.renames.is_empty());
}

#[test]
fn refreshed_account_order_preserves_draft_identity_and_removal_prunes_it() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _, store) = manual_account_names();
    let mut accounts = store.read().unwrap();
    accounts.accounts.swap(0, 1);
    window
        .mutator
        .settings
        .accounts
        .claude
        .adopt_accounts(accounts.clone());
    assert_eq!(
        crate::account_being_renamed(&window.mutator.settings, AccountProvider::Claude, 1)
            .unwrap()
            .text(),
        "personal label"
    );
    assert!(
        crate::account_being_renamed(&window.mutator.settings, AccountProvider::Claude, 0)
            .is_none()
    );
    accounts
        .accounts
        .retain(|account| account.id != DEFAULT_ACCOUNT);
    window
        .mutator
        .settings
        .accounts
        .claude
        .adopt_accounts(accounts);
    assert!(window.mutator.settings.accounts.claude.renames.is_empty());
    assert!(window
        .mutator
        .settings
        .accounts
        .claude
        .focused_rename
        .is_none());
}

#[test]
fn gemini_sign_in_code_field_accepts_full_callback_url_longer_than_claude_limit() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.mutator.settings_open = true;
    window.mutator.select_settings_page(SettingsPage::Providers);
    window.mutator.settings.accounts_open = Some(AccountProvider::Gemini);
    let panel = &mut window.mutator.settings.accounts.gemini;
    panel.login = Some(crate::AccountLogin::Gemini(crate::GeminiLogin::for_test()));
    panel.login_progress = Some(crate::LoginProgress::Waiting {
        url: format!("{}?client_id=test", crate::GEMINI_SIGN_IN_ADDRESS),
        code: None,
    });
    assert!(panel.awaits_code());
    let long_url = format!(
        "https://antigravity.google/oauth-callback?state=abc&code=4/{}&scope=openid",
        "x".repeat(1400)
    );
    assert!(long_url.len() > crate::MAX_SIGN_IN_CODE_BYTES);
    assert!(long_url.len() <= crate::MAX_GEMINI_SIGN_IN_CODE_BYTES);
    window.mutator.insert_sign_in_code(&long_url);
    assert!(window.mutator.settings.error.is_none());
    assert_eq!(
        window.mutator.settings.accounts.gemini.code.text(),
        long_url
    );

    // Claude keeps its tighter code-paste limit.
    window.mutator.settings.accounts_open = Some(AccountProvider::Claude);
    let claude = &mut window.mutator.settings.accounts.claude;
    claude.login = Some(crate::AccountLogin::Claude(crate::ClaudeLogin::for_test()));
    claude.login_progress = Some(crate::LoginProgress::Waiting {
        url: format!("{}?client_id=test", crate::CLAUDE_SIGN_IN_ADDRESSES[0]),
        code: None,
    });
    window.mutator.insert_sign_in_code(&long_url);
    assert!(window.mutator.settings.error.is_some());
    assert!(window
        .mutator
        .settings
        .accounts
        .claude
        .code
        .text()
        .is_empty());
}

#[test]
fn use_cli_login_and_remove_say_the_cli_profile_goes_and_ask_first() {
    seeddesk_test_seal::seal_test!();
    let provider = AccountProvider::Codex;
    let use_cli = AccountAction::UseCliLogin;
    let store = AccountsStore::discover(provider).unwrap();
    let mut added = ProviderAccounts::new(provider.label()).accounts.remove(0);
    added.id = WORK.into();
    added.label = "work@example.invalid".into();
    added.identity = Some(WORK.into());
    store.register(added).unwrap();
    let profile = store.profile(WORK).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    seeddesk_atomic_file::write(profile.join("config.toml"), b"# copied settings\n").unwrap();

    let mut window = HeadlessMutator::open();
    window.focus();
    window.mutator.select_settings();
    window.mutator.select_settings_page(SettingsPage::Providers);
    window.click_area(account_action_area_of(
        &window,
        provider,
        AccountAction::Manage,
    ));
    window.settle_filesystem();
    let login = crate::CodexLogin::for_test(Some(WORK));
    let panel = &mut window.mutator.settings.accounts.codex;
    panel.login_progress = Some(login.progress());
    panel.login = Some(crate::AccountLogin::Codex(login));
    // No Codex CLI answers here, so a confirmed switch is refused before it
    // touches anything, which shows the confirming press is the one that
    // tries it.
    window.mutator.executables.codex = std::path::PathBuf::from("/nonexistent/codex");
    let label = |window: &HeadlessMutator, action| {
        crate::account_action_label(provider, action, &window.mutator.settings)
    };

    window.mutator.account_action(provider, use_cli);
    window.settle_filesystem();
    let panel = &window.mutator.settings.accounts.codex;
    assert_eq!(panel.cli_login_asked.as_deref(), Some(WORK));
    assert_eq!(label(&window, use_cli), "Confirm");
    let asked = crate::cli_login_asked(panel).expect("the asked account is listed");
    let question = crate::cli_login_question(asked);
    assert_eq!(
        question,
        "Press Confirm to switch work@example.invalid to the CLI login and delete its own CLI profile: its sign-in, settings and Open in CLI conversations."
    );
    assert!(window.mutator.settings.error.is_none());
    assert!(profile.join("config.toml").exists());
    window.draw();

    window.mutator.cancel_account_removal();
    assert!(window
        .mutator
        .settings
        .accounts
        .codex
        .cli_login_asked
        .is_none());
    assert_eq!(label(&window, use_cli), "Use CLI login");
    window.mutator.account_action(provider, use_cli);
    window.mutator.account_action(provider, AccountAction::Copy);
    assert!(window
        .mutator
        .settings
        .accounts
        .codex
        .cli_login_asked
        .is_none());
    window.mutator.account_action(provider, use_cli);
    window.settle_filesystem();
    assert!(
        window.mutator.settings.error.is_none(),
        "nothing is tried yet"
    );

    window.mutator.account_action(provider, use_cli);
    window.settle_filesystem();
    let refused = format!("{:?}", window.mutator.settings.error);
    assert!(
        refused.contains("could not read the Codex CLI"),
        "{refused}"
    );
    assert!(profile.join("config.toml").exists(), "a refusal keeps it");

    let index = window
        .mutator
        .settings
        .accounts
        .codex
        .accounts
        .accounts
        .iter()
        .position(|account| account.id == WORK)
        .unwrap();
    window
        .mutator
        .account_action(provider, AccountAction::Remove(index));
    window.settle_filesystem();
    assert_eq!(
        window.mutator.settings.accounts.codex.removing.as_deref(),
        Some(WORK)
    );
    assert!(profile.exists());
    let account = &window.mutator.settings.accounts.codex.accounts.accounts[index];
    assert_eq!(
        crate::account_removal_question(provider, account),
        "Press Confirm to remove work@example.invalid and delete its CLI profile: its sign-in, settings and Open in CLI conversations."
    );
    window
        .mutator
        .account_action(provider, AccountAction::Remove(index));
    window.settle_filesystem();
    assert!(!profile.exists(), "the whole CLI profile is deleted");
    assert!(store.read().unwrap().account(WORK).is_none());
}
