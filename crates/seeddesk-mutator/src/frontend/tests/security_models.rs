//! Security models in the window, Daybreak Blue and Mythos: which accounts
//! show the badge, which models the choosers offer and when that changes, and
//! what a chat already on one keeps. The access itself is the backend's
//! (`crate::best_security_model`, `crate::security_account_status`);
//! these tests hand the window account snapshots and read what it shows.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::{security_promise, SecurityOffer, SecurityOffering};
use seeddesk_workflow::provider_accounts::ModelAccess;
use seeddesk_workflow::provider_usage::USAGE_STALE_AFTER_MS;

fn is_blue(model: AgentModel) -> bool {
    model.security_offering() == Some(SecurityOffering::DaybreakBlue)
}

fn offer(blue: Option<AgentModel>) -> SecurityOffer {
    SecurityOffer { blue, mythos: None }
}

/// The catalog's Daybreak Blue models, weakest first. Nothing here names
/// one, so the tests hold whatever the catalog offers.
fn blue_models() -> Vec<AgentModel> {
    let mut blue = AgentModel::ALL
        .into_iter()
        .filter(|model| is_blue(*model))
        .collect::<Vec<_>>();
    blue.sort_by_key(|model| model.spec().security_priority);
    assert!(blue.len() >= 2, "the catalog offers several Blue models");
    blue
}

fn provider_id(model: AgentModel) -> String {
    model
        .repair_model()
        .provider_id()
        .expect("a catalogued model names its provider id")
        .to_owned()
}

fn blue_access(models: &[AgentModel], read: u64) -> ModelAccess {
    let mut listed = models
        .iter()
        .map(|model| (provider_id(*model), Some(vec!["daybreakBlue".to_owned()])))
        .collect::<std::collections::BTreeMap<_, _>>();
    listed.insert(
        "ordinary-model".to_owned(),
        Some(vec!["standard".to_owned()]),
    );
    ModelAccess {
        read_unix_ms: read,
        models: listed,
        error: None,
    }
}

fn codex_accounts(access: Vec<Option<ModelAccess>>) -> crate::ProviderAccounts {
    let mut accounts = crate::ProviderAccounts::new("Codex");
    let login = accounts.accounts[0].clone();
    accounts.accounts = access
        .into_iter()
        .enumerate()
        .map(|(index, access)| {
            let mut account = login.clone();
            if index > 0 {
                account.id = format!("{index:032}");
                account.label = format!("account{index}@example.invalid");
            }
            account.model_access = access;
            account
        })
        .collect();
    accounts
}

fn window() -> HeadlessMutator {
    let mut window = HeadlessMutator::open();
    window.mutator.usage_polling = UsagePolling::Stopped;
    window.mutator.settings.enabled_providers = Backend::ALL.into();
    window
}

fn adopt(window: &mut HeadlessMutator, accounts: crate::ProviderAccounts, now: u64) {
    window
        .mutator
        .settings
        .accounts
        .get_mut(crate::AccountProvider::Codex)
        .adopt_accounts(accounts);
    window.mutator.refresh_security_offer(now);
}

fn offered_security(grid: &PickerGrid) -> Vec<AgentModel> {
    grid.choices()
        .filter_map(|choice| match choice {
            PickerChoice::Single(model) if model.is_security_model() => Some(model),
            _ => None,
        })
        .collect()
}

fn blue_status(
    now: u64,
    age_minutes: u64,
    access: crate::SecurityAccess,
    models: &[AgentModel],
    error: Option<&str>,
) -> crate::SecurityAccountStatus {
    crate::SecurityAccountStatus {
        offering: SecurityOffering::DaybreakBlue,
        access,
        checked_unix_ms: Some(now - age_minutes * 60_000),
        models: models.iter().copied().map(provider_id).collect(),
        error: error.map(str::to_owned),
    }
}

fn store_model_chat(window: &mut HeadlessMutator, identity: &str, model: AgentModel) -> usize {
    let mut created = test_created_record(identity, now_unix_ms());
    let TranscriptRecord::Created { agent, .. } = &mut created else {
        unreachable!("a created record describes the chat's agent")
    };
    *agent = Some(ChatAgent::chosen(model));
    window.store_recorded_chat(&created, &[])
}

fn render_usage_row_pixels(font: &Font, row: &crate::UsageRow) -> Vec<u8> {
    let mut pixels = vec![0_u8; 300 * 80 * 4];
    render_usage_row(
        &mut Canvas::over(&mut pixels, 300, 80, 1.0),
        font,
        10,
        232,
        row,
    );
    pixels
}

fn pixels_contain_color(pixels: &[u8], color: Color) -> bool {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] == [color.2, color.1, color.0])
}

#[test]
fn only_the_strongest_confirmed_blue_model_is_offered() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    let now = crate::now_unix_ms();
    let blue = blue_models();
    let (weaker, stronger) = (blue[0], blue[1]);
    adopt(
        &mut window,
        codex_accounts(vec![
            Some(blue_access(&[weaker], now)),
            Some(blue_access(&[stronger], now)),
            None,
        ]),
        now,
    );
    assert_eq!(window.mutator.security_offer, offer(Some(stronger)));
    let grid = window.mutator.picker_grid();
    assert_eq!(offered_security(&grid), [stronger]);
    assert_eq!(grid.security_rows(), 1);
    let row = grid
        .rows()
        .iter()
        .find(|row| row.is_security())
        .expect("the Blue row stands");
    assert_eq!(row.choices, [PickerChoice::Single(stronger)]);
    assert_eq!(
        PickerChoice::Single(stronger).description(),
        security_promise(SecurityOffering::DaybreakBlue)
    );
    let ordinary = PickerGrid::every_backend().choices().collect::<Vec<_>>();
    assert_eq!(
        grid.choices()
            .filter(|choice| *choice != PickerChoice::Single(stronger))
            .collect::<Vec<_>>(),
        ordinary,
        "every other choice is offered as without Blue"
    );
    for model in blue.iter().copied().filter(|model| *model != stronger) {
        assert!(!model_offered(
            model,
            &Backend::ALL.into(),
            offer(Some(stronger))
        ));
    }
}

#[test]
fn nothing_but_fresh_confirmation_offers_blue() {
    seeddesk_test_seal::seal_test!();
    let now = crate::now_unix_ms();
    let blue = blue_models();
    let fresh = || Some(blue_access(&blue, now));
    let failed = {
        let mut access = blue_access(&blue, now);
        access.error = Some("offline".to_owned());
        access
    };
    let disabled = {
        let mut accounts = codex_accounts(vec![fresh()]);
        accounts.accounts[0].enabled = false;
        accounts
    };
    let signed_out = {
        let mut accounts = codex_accounts(vec![fresh()]);
        accounts.accounts[0].signed_out = Some(now);
        accounts
    };
    for (case, accounts) in [
        ("never checked", codex_accounts(vec![None])),
        (
            "too old",
            codex_accounts(vec![Some(blue_access(
                &blue,
                now - USAGE_STALE_AFTER_MS - 1,
            ))]),
        ),
        ("check failed", codex_accounts(vec![Some(failed)])),
        ("switched off", disabled),
        ("signed out", signed_out),
    ] {
        let mut window = window();
        adopt(&mut window, accounts, now);
        assert_eq!(
            window.mutator.security_offer,
            SecurityOffer::default(),
            "{case}"
        );
        assert!(
            offered_security(&window.mutator.picker_grid()).is_empty(),
            "{case}"
        );
        assert_eq!(window.mutator.picker_grid().security_rows(), 0, "{case}");
    }
    let mut window = window();
    window.mutator.settings.enabled_providers = [Backend::Claude, Backend::Gemini].into();
    adopt(&mut window, codex_accounts(vec![fresh()]), now);
    assert_eq!(
        window.mutator.security_offer,
        SecurityOffer::default(),
        "Codex disabled"
    );
}

/// The open picker keeps its initial offer so tiles do not shift under the user; reopening or the
/// next closed refresh updates it, and lapsing while unused removes the tile.
#[test]
fn the_blue_offer_holds_still_while_the_picker_stands() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    let now = crate::now_unix_ms();
    let best = *blue_models().last().unwrap();
    window.focus();
    window.click_area(new_chat_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    assert!(window.mutator.picker.is_some());
    let opened = window.mutator.picker_grid();
    assert!(offered_security(&opened).is_empty());

    adopt(
        &mut window,
        codex_accounts(vec![Some(blue_access(&blue_models(), now))]),
        now,
    );
    assert_eq!(
        window.mutator.security_offer,
        SecurityOffer::default(),
        "the picker is in use"
    );
    assert_eq!(window.mutator.picker_grid(), opened);
    window.draw();

    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.picker.is_none());
    window.mutator.refresh_security_offer(now);
    assert_eq!(window.mutator.security_offer, offer(Some(best)));

    window.click_area(new_chat_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    let layout = window.mutator.picker_layout();
    let (_, tile) = *layout
        .options
        .iter()
        .find(|(choice, _)| *choice == PickerChoice::Single(best))
        .expect("the picker draws the Blue tile");
    window.draw();
    let frame = window.window_frame();
    let blue = crate::security_color(SecurityOffering::DaybreakBlue);
    assert!(
        frame.count_color(Some(tile), blue, 0) > 0,
        "the Blue tile carries the Blue badge"
    );
    window.keep_frame("picker-with-daybreak-blue");

    // The badge row grows the card rather than squeezing every tile.
    let without = picker_layout(
        DEFAULT_SIDEBAR_WIDTH,
        INITIAL_WIDTH,
        1400,
        false,
        &PickerGrid::every_backend(),
    );
    let with = picker_layout(
        DEFAULT_SIDEBAR_WIDTH,
        INITIAL_WIDTH,
        1400,
        false,
        &window.mutator.picker_grid(),
    );
    assert!(with.card.height > without.card.height);
    // The card already caps the ordinary rows a little below their natural
    // height; the Blue row is added on top, so no tile ends up shorter.
    assert!(with.options[0].1.height >= without.options[0].1.height);
    assert!(with.row_headings.iter().any(|(_, _, security)| *security));

    window.press_key(Keysym::Escape, None);
    adopt(
        &mut window,
        codex_accounts(vec![Some(blue_access(
            &blue_models(),
            now - USAGE_STALE_AFTER_MS - 1,
        ))]),
        now,
    );
    assert_eq!(window.mutator.security_offer, SecurityOffer::default());
}

/// A mixed chat's handover buttons offer what the picker offers, and keep
/// the Blue model the chat already speaks through even once access lapses
/// or a stronger Blue model is offered: its own choice is shown as it is.
#[test]
fn a_mixed_chat_keeps_the_blue_model_it_speaks_through() {
    let blue = blue_models();
    let (held, stronger) = (blue[0], *blue.last().unwrap());
    let every: BTreeSet<Backend> = Backend::ALL.into();
    let blue_in = |models: Vec<AgentModel>| {
        models
            .into_iter()
            .filter(|model| is_blue(*model))
            .collect::<Vec<_>>()
    };
    assert!(blue_in(crate::handover_models(&every, offer(None), None)).is_empty());
    assert_eq!(
        blue_in(crate::handover_models(&every, offer(Some(stronger)), None)),
        [stronger]
    );
    assert_eq!(
        blue_in(crate::handover_models(&every, offer(None), Some(held))),
        [held]
    );
    let both = blue_in(crate::handover_models(
        &every,
        offer(Some(stronger)),
        Some(held),
    ));
    assert!(both.contains(&held) && both.contains(&stronger) && both.len() == 2);
    assert!(
        blue_in(crate::handover_models(
            &[Backend::Claude].into(),
            offer(Some(stronger)),
            Some(held)
        ))
        .is_empty(),
        "a disabled backend's models have no button"
    );
}

#[test]
fn a_blue_chat_keeps_its_model_and_says_it_waits_for_blue() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    let model = blue_models()[0];
    let index = store_model_chat(&mut window, "00000000000000000000000000000b1e", model);
    assert_eq!(window.mutator.security_offer, SecurityOffer::default());
    let entry = &window.mutator.chats[index];
    assert_eq!(entry.chat.agent, ChatAgent::chosen(model));
    let facts = crate::chat_row_facts(
        entry,
        None,
        None,
        ChatLeadingIndicator::Status,
        crate::now_unix_ms(),
        None,
    );
    assert!(facts.iter().any(
        |fact| fact.text == crate::localization::text("fact.daybreak")
            && fact.sign
                == ChatFactSign::Model(crate::security_color(SecurityOffering::DaybreakBlue))
    ));
}

/// Codex usage rows show a Blue badge only on a fresh confirmation, a warning-colored unconfirmed
/// badge when a failed/stale check leaves it unconfirmed, and nothing otherwise; the card lists
/// Blue models or why confirmation failed.
#[test]
fn a_usage_row_badges_only_confirmed_or_unconfirmed_blue_access() {
    let font = test_font();
    let now = 1_786_200_000_000;
    let blue = blue_models();
    let status = |access: crate::SecurityAccess, models: &[AgentModel], error: Option<&str>| {
        blue_status(now, 5, access, models, error)
    };
    let painted = |security: Option<crate::SecurityAccountStatus>| {
        let mut row = crate::usage_rows(&crate::UsageReading::Pending, now).remove(0);
        row.account_label = Some("work".to_owned());
        row.security = security;
        let pixels = render_usage_row_pixels(&font, &row);
        (
            pixels_contain_color(
                &pixels,
                crate::security_color(SecurityOffering::DaybreakBlue),
            ),
            pixels_contain_color(&pixels, crate::usage_low_text_color()),
            usage_card_account_facts(&row, now),
        )
    };
    let (blue_badge, warning, card) = painted(Some(status(
        crate::SecurityAccess::Available,
        &blue[..2],
        None,
    )));
    assert!(blue_badge && !warning);
    let card = card.expect("the card names the account's Blue models");
    for model in &blue[..2] {
        assert!(card.contains(model.short_label()), "{card}");
    }

    let (blue_badge, warning, card) = painted(Some(status(
        crate::SecurityAccess::Stale,
        &blue[..1],
        Some("offline"),
    )));
    assert!(
        !blue_badge && warning,
        "unconfirmed access is never shown as Blue"
    );
    let card = card.unwrap();
    assert!(
        card.contains("not confirmed") && card.contains("5m"),
        "{card}"
    );

    for access in [
        crate::SecurityAccess::Unavailable,
        crate::SecurityAccess::Unknown,
    ] {
        assert_eq!(
            painted(Some(status(access, &[], None))),
            (false, false, None),
            "{access:?}"
        );
    }
    assert_eq!(painted(None), (false, false, None));
    // A stale check that never confirmed Blue claims nothing either.
    assert_eq!(
        painted(Some(status(crate::SecurityAccess::Stale, &[], None))),
        (false, false, None)
    );
}

/// Settings says, on each Codex account's row, what that account has once
/// any listed account has or had Blue.
#[test]
fn settings_names_each_accounts_security_access() {
    let now = 1_786_200_000_000;
    let blue = blue_models();
    let status = |access, models: &[AgentModel], error: Option<&str>| {
        blue_status(now, 20, access, models, error)
    };
    let described = |status: &crate::SecurityAccountStatus, now| {
        crate::security_account_text(status, now).expect("a Codex account's row says something")
    };
    let available = described(
        &status(crate::SecurityAccess::Available, &blue[..1], None),
        now,
    );
    assert_eq!(
        available,
        format!("Daybreak Blue: {}", blue[0].short_label())
    );
    let old = described(&status(crate::SecurityAccess::Stale, &blue[..1], None), now);
    assert!(old.contains("last confirmed 20m ago"), "{old}");
    assert!(old.contains("Blue chats wait"), "{old}");
    let failed = described(
        &status(crate::SecurityAccess::Stale, &blue[..1], Some("offline")),
        now,
    );
    assert!(failed.contains("the last check failed"), "{failed}");
    assert_eq!(
        described(&status(crate::SecurityAccess::Unavailable, &[], None), now),
        "No Daybreak Blue"
    );
    assert_eq!(
        described(&status(crate::SecurityAccess::Unknown, &[], None), now),
        "Daybreak Blue not checked yet"
    );
}

fn mythos_model() -> AgentModel {
    AgentModel::ALL
        .into_iter()
        .find(|model| model.security_offering() == Some(SecurityOffering::Mythos))
        .expect("the catalog offers a Mythos model")
}

fn adopt_claude(
    window: &mut HeadlessMutator,
    change: impl FnOnce(&mut crate::ProviderAccount),
    now: u64,
) {
    let mut accounts = crate::ProviderAccounts::new("Claude");
    change(&mut accounts.accounts[0]);
    window
        .mutator
        .settings
        .accounts
        .get_mut(crate::AccountProvider::Claude)
        .adopt_accounts(accounts);
    window.mutator.refresh_security_offer(now);
}

#[test]
fn a_mythos_account_offers_mythos_beside_blue() {
    seeddesk_test_seal::seal_test!();
    let now = crate::now_unix_ms();
    let mythos = mythos_model();
    let blue = *blue_models().last().unwrap();
    let mut window = window();
    adopt_claude(&mut window, |account| account.mythos = true, now);
    assert_eq!(
        offered_security(&window.mutator.picker_grid()),
        [mythos],
        "Mythos needs no Codex account"
    );
    adopt(
        &mut window,
        codex_accounts(vec![Some(blue_access(&[blue], now))]),
        now,
    );
    let grid = window.mutator.picker_grid();
    assert_eq!(grid.security_rows(), 1);
    let row = grid
        .rows()
        .iter()
        .find(|row| row.is_security())
        .expect("the row of security models stands");
    assert_eq!(row.heading, "Security Models");
    assert_eq!(
        row.choices,
        [PickerChoice::Single(blue), PickerChoice::Single(mythos)]
    );
    assert_eq!(
        PickerChoice::Single(mythos).description(),
        security_promise(SecurityOffering::Mythos)
    );
    assert!(
        crate::handover_models(&Backend::ALL.into(), window.mutator.security_offer, None)
            .contains(&mythos)
    );

    window.focus();
    window.click_area(new_chat_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    window.draw();
    let layout = window.mutator.picker_layout();
    let frame = window.window_frame();
    for (choice, offering) in [
        (blue, SecurityOffering::DaybreakBlue),
        (mythos, SecurityOffering::Mythos),
    ] {
        let (_, tile) = *layout
            .options
            .iter()
            .find(|(option, _)| *option == PickerChoice::Single(choice))
            .expect("the picker draws the tile");
        assert!(
            frame.count_color(Some(tile), crate::security_color(offering), 0) > 0,
            "{offering:?}"
        );
    }
    window.keep_frame("picker-with-security-models");
    window.press_key(Keysym::Escape, None);

    for (case, change) in [
        (
            "not marked",
            (|_: &mut crate::ProviderAccount| {}) as fn(&mut crate::ProviderAccount),
        ),
        ("switched off", |account| {
            account.mythos = true;
            account.enabled = false;
        }),
        ("signed out", |account| {
            account.mythos = true;
            account.signed_out = Some(1);
        }),
    ] {
        adopt_claude(&mut window, change, now);
        assert_eq!(window.mutator.security_offer.mythos, None, "{case}");
        assert_eq!(
            offered_security(&window.mutator.picker_grid()),
            [blue],
            "{case}"
        );
    }
    window.mutator.settings.enabled_providers = [Backend::Codex].into();
    adopt_claude(&mut window, |account| account.mythos = true, now);
    assert_eq!(
        window.mutator.security_offer,
        offer(Some(blue)),
        "Claude disabled"
    );
}

/// Claude usage rows show the Mythos badge whenever marked and signed in regardless of reading age
/// (unlike Blue), and its card and waiting Mythos chats state this.
#[test]
fn a_claude_account_is_badged_and_described_by_its_mythos_mark() {
    seeddesk_test_seal::seal_test!();
    let font = test_font();
    let now = 1_786_200_000_000;
    let mythos = mythos_model();
    let painted = |mythos: bool, signed_out: Option<u64>| {
        let mut account = crate::ProviderAccount::default_account("Claude");
        account.mythos = mythos;
        account.signed_out = signed_out;
        let row = crate::account_usage_row(crate::AccountProvider::Claude, &account, now);
        let pixels = render_usage_row_pixels(&font, &row);
        let drawn = pixels_contain_color(&pixels, crate::security_color(SecurityOffering::Mythos));
        let badge = crate::SecurityBadge::of(row.security.as_ref());
        (
            drawn,
            badge.map(|badge| (badge.label(), badge.spoken())),
            usage_card_account_facts(&row, now),
        )
    };
    let (drawn, badge, card) = painted(true, None);
    assert!(drawn);
    assert_eq!(badge, Some(("Mythos", "Mythos")));
    assert_eq!(card.as_deref(), Some("Marked as having Mythos"));
    for (mythos, signed_out) in [(false, None), (true, Some(now))] {
        let (drawn, badge, card) = painted(mythos, signed_out);
        assert_eq!((drawn, badge), (false, None));
        assert!(
            !card.unwrap_or_default().contains("Mythos"),
            "nothing is said of Mythos without access"
        );
    }

    let mut window = window();
    let index = store_model_chat(&mut window, "00000000000000000000000000000b1f", mythos);
    let facts = crate::chat_row_facts(
        &window.mutator.chats[index],
        None,
        None,
        ChatLeadingIndicator::Status,
        crate::now_unix_ms(),
        None,
    );
    assert!(facts
        .iter()
        .any(|fact| fact.text == crate::localization::text("fact.mythos")
            && fact.sign == ChatFactSign::Model(crate::security_color(SecurityOffering::Mythos))));
}
