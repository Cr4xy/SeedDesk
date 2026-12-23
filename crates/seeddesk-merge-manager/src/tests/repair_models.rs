use super::*;
use seeddesk_workflow::provider_accounts::{ProviderAccount, ProviderAccounts};
use seeddesk_workflow::provider_usage::{
    CodexCapacity, CodexCredits, ProviderCapacity, UsageSnapshot, UsageWindow,
};

const ASTRA: RepairModel = RepairModel::CodexAstra63;
const OPUS: RepairModel = RepairModel::ClaudeOpus56;
const NOW: u64 = 1_790_000_000_000;
const EVERY_BACKEND: [RepairBackend; 3] = [
    RepairBackend::Codex,
    RepairBackend::Claude,
    RepairBackend::Gemini,
];

fn model_of(outcome: &RepairModelOutcome) -> Option<RepairModel> {
    match outcome {
        RepairModelOutcome::Model(model) => Some(*model),
        RepairModelOutcome::Wait(_) => None,
    }
}

#[track_caller]
fn repair_chat_fixture(
    state_name: &str,
    operation_id: &str,
    attempt: u32,
    proposal_id: Option<&str>,
) -> TestManagerFixture {
    let builder = TestManagerFixture::builder();
    let repair = RepairRecord {
        proposal_id: proposal_id.map(str::to_owned),
        attempt,
        ..test_repair_record(operation_id, &builder.base_oid, ASTRA)
    };
    let mut builder = builder
        .git_state(state_name)
        .validation_dir()
        .phase(test_repair_chat_phase(
            operation_id.to_owned(),
            GitOperationKind::ValidationFailure,
            proposal_id.map(str::to_owned),
        ))
        .repair(repair);
    if let Some(proposal_id) = proposal_id {
        let proposal = test_proposal(
            proposal_id,
            builder.repo(),
            &builder.base_oid,
            &builder.base_oid,
            ProposalStatus::AwaitingConflictRepair {
                operation_id: operation_id.to_owned(),
            },
        );
        builder = builder.proposal(proposal);
    }
    builder.build()
}

fn set_codex_credits(account: &mut ProviderAccount, has_credits: bool) {
    account.usage.codex_capacity = Some(CodexCapacity {
        credits: Some(CodexCredits {
            has_credits,
            unlimited: false,
        }),
        ..CodexCapacity::default()
    });
}

/// A repair whose model failed climbs one picker row, to the model the
/// random source picks there; within the top row it goes to another model
/// of that row. The manager hands the choice the injected source.
#[test]
fn a_failed_repair_climbs_the_picker_by_the_injected_random_source() {
    let capacity = RepairCapacity::default();
    let rows = RepairModel::picker_rows().collect::<Vec<_>>();
    for (row, models) in rows.iter().enumerate().skip(1) {
        for from in *models {
            let chosen = model_of(&choose_repair_model(
                |count| count - 1,
                &capacity,
                &EVERY_BACKEND,
                Some(*from),
                &[],
                &[],
            ))
            .unwrap();
            assert_eq!(chosen.picker_row(), Some(row - 1), "from {}", from.label());
            assert!(chosen.spec().unwrap().codex_access_program.is_none());
        }
    }
    let first = |pick: fn(usize) -> usize| {
        model_of(&choose_repair_model(
            pick,
            &capacity,
            &EVERY_BACKEND,
            Some(ASTRA),
            &[],
            &[],
        ))
        .unwrap()
    };
    assert_eq!(first(|_| 0), rows[0][1]);
    assert_eq!(first(|count| count - 1), rows[0][rows[0].len() - 1]);
    // A repair without a model of its own starts in the top row too.
    assert_eq!(
        model_of(&choose_repair_model(
            |_| 0,
            &capacity,
            &EVERY_BACKEND,
            None,
            &[],
            &[]
        )),
        Some(rows[0][0])
    );
}

/// With no provider enabled the repair waits, saying so plainly, rather than
/// stopping; it looks again after the ordinary interval.
#[test]
fn no_enabled_provider_waits_with_a_plain_reason() {
    let capacity = RepairCapacity {
        now_unix_ms: NOW,
        ..RepairCapacity::default()
    };
    let RepairModelOutcome::Wait(wait) =
        choose_repair_model(|_| 0, &capacity, &[], Some(ASTRA), &[], &[])
    else {
        panic!("nothing enabled must wait");
    };
    assert_eq!(
        wait.retry_not_before_unix_ms,
        capacity.now_unix_ms + 300_000
    );
    assert!(
        wait.reason
            .starts_with("No AI provider is enabled in Mutator Settings → Providers"),
        "{}",
        wait.reason
    );
}

/// A repair waiting because no provider was enabled resumes by itself once
/// one is: the retry hands it back to the launch check, which moves it to a
/// model of an enabled provider.
#[test]
fn a_repair_waiting_for_a_provider_resumes_once_one_is_enabled() {
    let operation_id = "no-provider";
    let fixture = repair_chat_fixture("no-provider-state", operation_id, 1, None);

    advance_repair_after_failure(&fixture.shared, operation_id, ASTRA, "Astra came to rest")
        .unwrap();
    {
        let state = fixture.state();
        assert!(matches!(
            &state.persistent.phase,
            ManagerPhase::WaitingForRepairCapacity { reason, .. }
                if reason.contains("No AI provider is enabled")
        ));
        assert_eq!(state.persistent.repairs[0].model, ASTRA);
    }

    enable_repair_providers(&fixture.shared, &["claude"]);
    {
        let mut state = fixture.state();
        let ManagerPhase::WaitingForRepairCapacity {
            retry_not_before_unix_ms,
            ..
        } = &mut state.persistent.phase
        else {
            unreachable!();
        };
        *retry_not_before_unix_ms = 0;
    }
    assert!(resume_repair_after_capacity_wait(&fixture.shared).unwrap());
    assert!(matches!(
        prepare_repair_model_for_launch(&fixture.shared, operation_id).unwrap(),
        RepairLaunchPreparation::Ready
    ));
    let state = fixture.state();
    let repair = &state.persistent.repairs[0];
    assert_eq!(repair.backend, RecordedRepairBackend::Claude);
    assert!(repair.model.is_flagship(), "{}", repair.model.label());
    assert_eq!(
        repair.attempt, 1,
        "moving at launch counts no failed attempt"
    );
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::RepairingInChat { .. }
    ));
}

#[test]
fn a_model_that_comes_to_rest_without_a_result_hands_the_same_chat_to_the_next() {
    let builder = TestManagerFixture::builder();
    let operation_id = "attempt-ended".to_owned();
    let chat_id = "mutator/0123456789abcdef0123456789abcdef/chat-3".to_owned();
    let binding = RepairChatBinding {
        repositories: Vec::new(),
        chat_id: chat_id.clone(),
        worktree: builder.repo().to_path_buf(),
        base_oid: builder.base_oid.clone(),
    };
    let repair = RepairRecord {
        attempt: 2,
        repair_chat: Some(binding.clone()),
        instruction_id: Some("instruction-2".to_owned()),
        ..test_repair_record(&operation_id, &builder.base_oid, ASTRA)
    };
    let fixture = builder
        .git_state("attempt-ended-state")
        .validation_dir()
        .repair(repair)
        .build_with(|_, persistent| {
            persistent.phase = repair_chat_phase(&persistent.repairs[0], persistent);
        });
    enable_every_repair_provider(&fixture.shared);

    // A report about an instruction that is no longer current ends nothing.
    end_repair_chat_attempt(&fixture.shared, &operation_id, &chat_id, "instruction-1").unwrap();
    assert_eq!(fixture.state().persistent.repairs[0].model, ASTRA);
    assert!(
        end_repair_chat_attempt(&fixture.shared, &operation_id, "another", "instruction-2")
            .is_err()
    );

    end_repair_chat_attempt(&fixture.shared, &operation_id, &chat_id, "instruction-2").unwrap();
    let state = fixture.state();
    let repair = &state.persistent.repairs[0];
    assert_eq!(repair.model, OPUS);
    assert_eq!(
        repair.attempt, 2,
        "the next attempt is counted when it is published"
    );
    assert_eq!(repair.instruction_id, None);
    assert_eq!(repair.repair_chat.as_ref(), Some(&binding));
    assert!(matches!(
        &state.persistent.phase,
        ManagerPhase::RepairingInChat {
            model: OPUS,
            instruction_id: None,
            repair_chat: Some(bound),
            ..
        } if bound == &binding
    ));
    assert!(state.events.iter().any(|event| matches!(
        &event.kind,
        ManagerEventKind::RepairChatAttemptEnded {
            model: ASTRA,
            attempt: 2,
            ..
        }
    )));
}

/// Every enabled model of the top row failing while its usage could not be
/// read pauses the repair for five minutes rather than cycling without end.
#[test]
fn unknown_failures_across_the_enabled_top_row_enter_the_five_minute_wait() {
    let operation_id = "unknown-capacity";
    let fixture = repair_chat_fixture("unknown-capacity-state", operation_id, 0, None);
    enable_repair_providers(&fixture.shared, &["codex", "claude"]);
    let top = RepairModel::picker_rows()
        .next()
        .unwrap()
        .iter()
        .copied()
        .filter(|model| {
            matches!(
                model.backend(),
                Some(RepairBackend::Codex | RepairBackend::Claude)
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(top[0], ASTRA);

    let mut before_wait = 0;
    for (index, failed) in top.iter().enumerate() {
        assert_eq!(fixture.state().persistent.repairs[0].model, *failed);
        before_wait = unix_millis();
        advance_repair_after_failure(
            &fixture.shared,
            operation_id,
            *failed,
            "failed with unknown usage",
        )
        .unwrap();
        let waiting = matches!(
            fixture.state().persistent.phase,
            ManagerPhase::WaitingForRepairCapacity { .. }
        );
        assert_eq!(waiting, index + 1 == top.len(), "after {}", failed.label());
    }

    let after_wait = unix_millis();
    let state = fixture.state();
    assert_eq!(
        state.persistent.repairs[0].unknown_usage_terminal_failures,
        top
    );
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::WaitingForRepairCapacity {
            ref operation_id,
            retry_not_before_unix_ms,
            ref reason,
        } if operation_id == "unknown-capacity"
            && retry_not_before_unix_ms >= before_wait.saturating_add(300_000)
            && retry_not_before_unix_ms <= after_wait.saturating_add(300_000)
            && reason.contains("failed while its usage could not be read")
    ));
}

#[test]
fn completed_repair_failures_remain_automatic_after_many_attempts() {
    let operation_id = "retry-forever";
    let fixture = repair_chat_fixture(
        "retry-forever-state",
        operation_id,
        48,
        Some("retry-proposal"),
    );
    enable_every_repair_provider(&fixture.shared);
    advance_repair_after_failure(
        &fixture.shared,
        operation_id,
        ASTRA,
        "attempt 48 ended without a result",
    )
    .unwrap();
    let state = fixture.state();
    assert_eq!(state.persistent.repairs[0].attempt, 48);
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::RepairingInChat { .. }
    ));
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::AwaitingConflictRepair { .. }
    ));
}

const SECOND: &str = "11111111111111111111111111111111";
const THIRD: &str = "03eab00a0000000000000000000000ff";

fn listed_account(
    id: &str,
    name: &str,
    windows: &[(Option<&str>, u32, Option<u64>)],
    now: u64,
) -> ProviderAccount {
    let mut account = ProviderAccount::default_account("Claude");
    account.id = id.to_owned();
    account.name = Some(name.to_owned());
    account.usage.record_reading(
        windows
            .iter()
            .map(|(scope, used_percent, resets_at_unix_ms)| UsageWindow {
                label: "weekly".to_owned(),
                scope: scope.map(str::to_owned),
                used_percent: *used_percent,
                resets_at_unix_ms: *resets_at_unix_ms,
            })
            .collect(),
        now,
    );
    account
}

fn accounts_of(accounts: Vec<ProviderAccount>) -> ProviderAccounts {
    let mut listed = ProviderAccounts::new("Claude");
    listed.accounts = accounts;
    listed
}

fn single_account(
    id: &str,
    name: &str,
    windows: &[(Option<&str>, u32, Option<u64>)],
    now: u64,
) -> Option<ProviderAccounts> {
    Some(accounts_of(vec![listed_account(id, name, windows, now)]))
}

const CODEX_AND_CLAUDE: [RepairBackend; 2] = [RepairBackend::Codex, RepairBackend::Claude];

#[test]
fn an_exhausted_default_account_leaves_opus_to_a_second_account() {
    let capacity = RepairCapacity {
        now_unix_ms: NOW,
        // The shared snapshot reads only the default login, which is spent;
        // the account lists decide instead.
        snapshot: UsageSnapshot {
            codex: weekly_usage(100, NOW),
            claude: weekly_usage(100, NOW),
            ..UsageSnapshot::default()
        },
        codex: single_account(
            DEFAULT_ACCOUNT,
            "Main",
            &[(None, 100, Some(NOW + 86_400_000))],
            NOW,
        ),
        claude: Some(accounts_of(vec![
            listed_account(
                DEFAULT_ACCOUNT,
                "Main",
                &[
                    (None, 100, Some(NOW + 3_600_000)),
                    (Some("Fable"), 100, None),
                ],
                NOW,
            ),
            listed_account(
                SECOND,
                "Second",
                &[(None, 17, None), (Some("Fable"), 100, None)],
                NOW,
            ),
        ])),
        gemini: None,
    };
    assert_eq!(
        capacity.standing(OPUS).capacity,
        ProviderCapacity::Included(83),
        "the best account answers for Opus"
    );
    assert_eq!(
        capacity.standing(ASTRA).capacity,
        ProviderCapacity::Unavailable
    );
    // A used-up Fable week keeps Fable off both accounts, not Opus.
    for fable in [RepairModel::ClaudeFable51, RepairModel::ClaudeFable52] {
        assert_eq!(
            capacity.standing(fable).capacity,
            ProviderCapacity::Unavailable
        );
    }
    let picks: [fn(usize) -> usize; 2] = [|_| 0, |count| count - 1];
    for pick in picks {
        assert_eq!(
            model_of(&choose_repair_model(
                pick,
                &capacity,
                &CODEX_AND_CLAUDE,
                None,
                &[],
                &[]
            )),
            Some(OPUS)
        );
    }
}

/// Without account lists, the snapshot of the provider's own login judges
/// each model by itself, so a limit scoped to one Claude family stops that
/// family alone.
#[test]
fn the_default_claude_reading_limits_each_model_by_its_own_windows() {
    let mut claude = weekly_usage(40, NOW);
    claude.windows.push(UsageWindow {
        label: "weekly".to_owned(),
        scope: Some("Fable".to_owned()),
        used_percent: 100,
        resets_at_unix_ms: None,
    });
    let capacity = RepairCapacity {
        now_unix_ms: NOW,
        snapshot: UsageSnapshot {
            claude,
            ..UsageSnapshot::default()
        },
        ..RepairCapacity::default()
    };
    assert_eq!(
        capacity.standing(OPUS).capacity,
        ProviderCapacity::Included(60)
    );
    assert_eq!(
        capacity.standing(RepairModel::ClaudeFable52).capacity,
        ProviderCapacity::Unavailable
    );
    assert_eq!(
        model_of(&choose_repair_model(
            |count| count - 1,
            &capacity,
            &[RepairBackend::Claude],
            Some(OPUS),
            &[],
            &[]
        )),
        Some(OPUS),
        "Fable is used up, so the cycle retries Opus"
    );
}

#[test]
fn every_account_exhausted_waits_until_the_earliest_known_reset() {
    let two_minutes = NOW + 120_000;
    let capacity = RepairCapacity {
        now_unix_ms: NOW,
        snapshot: UsageSnapshot::default(),
        codex: single_account(
            DEFAULT_ACCOUNT,
            "Main",
            &[(None, 100, Some(NOW + 3 * 86_400_000))],
            NOW,
        ),
        claude: Some(accounts_of(vec![
            listed_account(
                DEFAULT_ACCOUNT,
                "Main",
                &[(None, 100, Some(NOW + 3_600_000))],
                NOW,
            ),
            listed_account(THIRD, "Third", &[(None, 100, Some(two_minutes))], NOW),
        ])),
        gemini: None,
    };
    let wait = |capacity: &RepairCapacity| match choose_repair_model(
        |_| 0,
        capacity,
        &CODEX_AND_CLAUDE,
        Some(ASTRA),
        &[],
        &[],
    ) {
        RepairModelOutcome::Wait(wait) => wait,
        RepairModelOutcome::Model(model) => panic!("{} was chosen", model.label()),
    };
    let first = wait(&capacity);
    assert_eq!(first.retry_not_before_unix_ms, two_minutes);
    for fragment in [
        format!("Neither {}, ", ASTRA.label()),
        format!("{}: Main has used up its limit until", ASTRA.label()),
        format!("{}: Main has used up its limit until", OPUS.label()),
        "Third has used up its limit until".to_owned(),
        "Automatic repair tries again at".to_owned(),
    ] {
        assert!(
            first.reason.contains(&fragment),
            "{fragment}: {}",
            first.reason
        );
    }
    assert!(!first.reason.contains('@'));

    // With every reset further away than the ordinary interval, the interval
    // decides.
    let mut later = capacity.clone();
    later.claude = single_account(
        DEFAULT_ACCOUNT,
        "Main",
        &[(None, 100, Some(NOW + 3_600_000))],
        NOW,
    );
    assert_eq!(wait(&later).retry_not_before_unix_ms, NOW + 300_000);
}

#[test]
fn credit_backed_repair_capacity_survives_exhausted_windows_and_is_spent_last() {
    for weekly in [31, 100] {
        let mut account = listed_account(DEFAULT_ACCOUNT, "Main", &[(None, weekly, None)], NOW);
        account.usage.windows.push(UsageWindow {
            label: "5-hour".into(),
            scope: None,
            used_percent: 100,
            resets_at_unix_ms: Some(NOW + 120_000),
        });
        set_codex_credits(&mut account, true);
        let mut capacity = RepairCapacity {
            now_unix_ms: NOW,
            snapshot: UsageSnapshot {
                claude: weekly_usage(100, NOW),
                ..UsageSnapshot::default()
            },
            codex: Some(accounts_of(vec![account.clone()])),
            claude: None,
            gemini: None,
        };
        let choose = |capacity: &RepairCapacity, exhausted: &[RepairModel]| {
            model_of(&choose_repair_model(
                |_| 0,
                capacity,
                &CODEX_AND_CLAUDE,
                None,
                exhausted,
                &[],
            ))
        };
        assert_eq!(capacity.standing(ASTRA).capacity, ProviderCapacity::Credits);
        assert!(capacity.standing(ASTRA).refused.is_empty());
        assert_eq!(choose(&capacity, &[]), Some(ASTRA));
        assert_eq!(choose(&capacity, &[ASTRA]), None);
        // Prefer included Claude usage over purchased Codex usage; no exchange
        // rate or invented percentage stands in for the credits.
        capacity.snapshot.claude = weekly_usage(99, NOW);
        assert_eq!(choose(&capacity, &[]), Some(OPUS));
        capacity.snapshot.claude = weekly_usage(100, NOW);
        // The default-login snapshot follows the same policy before any list exists.
        capacity.codex = None;
        capacity.snapshot.codex = account.usage.clone();
        assert_eq!(capacity.standing(ASTRA).capacity, ProviderCapacity::Credits);
        set_codex_credits(&mut account, false);
        capacity.codex = Some(accounts_of(vec![account.clone()]));
        assert_eq!(choose(&capacity, &[]), None);
        set_codex_credits(&mut account, true);
        account
            .failures
            .insert(ASTRA.provider_id().unwrap().into(), NOW);
        account.usage.read_unix_ms = Some(NOW + 61_000);
        capacity.now_unix_ms = NOW + 61_001;
        capacity.codex = Some(accounts_of(vec![account]));
        assert_eq!(choose(&capacity, &[]), None);
    }
}

#[test]
fn the_default_codex_reading_keeps_exact_model_restrictions_with_credits() {
    let mut account = listed_account(
        DEFAULT_ACCOUNT,
        "Main",
        &[
            (None, 100, None),
            (Some(ASTRA.provider_id().unwrap()), 100, None),
        ],
        NOW,
    );
    set_codex_credits(&mut account, true);
    let capacity = RepairCapacity {
        now_unix_ms: NOW,
        snapshot: UsageSnapshot {
            codex: account.usage,
            ..UsageSnapshot::default()
        },
        ..RepairCapacity::default()
    };
    assert_eq!(
        capacity.standing(ASTRA).capacity,
        ProviderCapacity::Unavailable
    );
    assert_eq!(
        capacity.standing(RepairModel::CodexSol61).capacity,
        ProviderCapacity::Credits
    );
}
