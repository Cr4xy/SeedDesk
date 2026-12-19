use super::*;

#[test]
fn the_chats_an_opening_starts_step_one_at_a_time_inside_their_range() {
    let own = ChatAgent::chosen(AgentModel::ClaudeOpus);
    let stepped = |starts: usize, step: StartsStep| {
        let mut fleet = PreparedFleet {
            own: starts,
            also: Vec::new(),
        }
        .sanitized();
        fleet.step(0, step);
        fleet.own
    };
    assert_eq!(stepped(1, StartsStep::More), 2);
    assert_eq!(stepped(2, StartsStep::Fewer), 1);
    assert_eq!(
        stepped(1, StartsStep::Fewer),
        0,
        "the original model may leave a prepared opening"
    );
    assert_eq!(
        stepped(MAX_PREPARED_STARTS, StartsStep::More),
        MAX_PREPARED_STARTS,
        "each further chat is a worktree and an agent of its own, so the keystroke that \
         starts them stops at the cap"
    );
    // A number from outside the range — a hand-written sidecar — is
    // brought into it by the step that would have kept it there.
    assert_eq!(stepped(0, StartsStep::Fewer), 0);
    assert_eq!(
        stepped(MAX_PREPARED_STARTS + 40, StartsStep::More),
        MAX_PREPARED_STARTS
    );
    assert_eq!(starts_label(0), "0 chats");
    assert_eq!(starts_label(1), "1 chat");
    assert_eq!(starts_label(3), "3 chats");
    let zero = PreparedFleet {
        own: 0,
        also: Vec::new(),
    };
    assert!(!zero.step_is_offered(0, StartsStep::Fewer));
    assert!(zero.step_is_offered(0, StartsStep::More));
    assert!(PreparedFleet::default().step_is_offered(0, StartsStep::Fewer));

    // An added model's own stepper moves the same way, and the step below
    // its last chat is the model leaving the opening.
    let mut fleet = PreparedFleet::default();
    assert!(fleet.add(ChatAgent::chosen(AgentModel::CodexSol), own));
    assert_eq!(fleet.line_chats(1), Some(1));
    assert!(fleet.step(1, StartsStep::More));
    assert_eq!(fleet.line_chats(1), Some(2));
    assert!(fleet.step(1, StartsStep::Fewer));
    assert!(fleet.step(1, StartsStep::Fewer));
    assert_eq!(
        fleet,
        PreparedFleet::default(),
        "one step below an added model's last chat is that model leaving the opening"
    );
    assert!(
        !fleet.step(1, StartsStep::Fewer),
        "a line no model stands on answers no stepper"
    );
}

#[test]
fn an_opening_takes_on_every_model_it_is_given_inside_one_cap() {
    let own = ChatAgent::chosen(AgentModel::ClaudeOpus);
    let codex = ChatAgent::chosen(AgentModel::CodexSol);
    let gemini = ChatAgent::chosen(AgentModel::GeminiNeon);
    let mut fleet = PreparedFleet::default();
    for _ in 0..2 {
        assert!(fleet.step(0, StartsStep::More));
    }
    for model in [codex, gemini] {
        for _ in 0..3 {
            assert!(fleet.add(model, own));
        }
    }
    assert_eq!(
        fleet,
        PreparedFleet {
            own: 3,
            also: vec![
                FleetEntry {
                    agent: codex,
                    chats: 3,
                },
                FleetEntry {
                    agent: gemini,
                    chats: 3,
                },
            ],
        },
        "a model asked for again takes one more chat rather than a second line"
    );
    assert_eq!(fleet.total(), 9);
    assert_eq!(fleet.models(), 3);
    assert_eq!(
        fleet.copies(own),
        [
            FleetEntry {
                agent: own,
                chats: 2
            },
            FleetEntry {
                agent: codex,
                chats: 3,
            },
            FleetEntry {
                agent: gemini,
                chats: 3,
            },
        ],
        "the chat the opening was written in is one of the chats its own model takes"
    );
    assert_eq!(
        fleet.diagnostic(own),
        format!(
            "{}:3,{}:3,{}:3",
            own.diagnostic_model(),
            codex.diagnostic_model(),
            gemini.diagnostic_model()
        ),
        "the record says what the keystroke costs — each model and its count — and never \
         a word the user wrote"
    );

    assert!(
        fleet.add(own, own),
        "the chat's own model is asked for on the same tiles as every other"
    );
    assert_eq!(fleet.own, 4);

    let mut full = PreparedFleet::default();
    while full.may_add() {
        assert!(
            full.add(ChatAgent::chosen(AgentModel::CodexLuna), own)
                || full.add(ChatAgent::chosen(AgentModel::GeminiNeon), own)
        );
    }
    assert_eq!(full.total(), MAX_PREPARED_FLEET_CHATS);
    assert!(!full.add(ChatAgent::chosen(AgentModel::ClaudeSonnet), own));
    assert!(!full.step_is_offered(0, StartsStep::More));
    assert!(!full.step(0, StartsStep::More));
}

#[test]
fn a_fleet_from_outside_the_range_is_brought_into_it() {
    let codex = ChatAgent::chosen(AgentModel::CodexSol);
    let sanitized = PreparedFleet {
        own: MAX_PREPARED_STARTS + 5,
        also: vec![
            FleetEntry {
                agent: codex,
                chats: MAX_PREPARED_STARTS + 2,
            },
            FleetEntry {
                agent: codex,
                chats: 2,
            },
            FleetEntry {
                agent: ChatAgent::Mixed,
                chats: 0,
            },
            FleetEntry {
                agent: ChatAgent::chosen(AgentModel::GeminiNeon),
                chats: 4,
            },
        ],
    }
    .sanitized();
    assert_eq!(
        sanitized,
        PreparedFleet {
            own: MAX_PREPARED_STARTS,
            also: vec![FleetEntry {
                agent: codex,
                chats: MAX_PREPARED_STARTS,
            }],
        },
        "each model is held to its own cap and named once, and what the whole cap leaves \
         no room for is dropped rather than kept as a model starting nothing"
    );
    assert_eq!(sanitized.total(), MAX_PREPARED_FLEET_CHATS);
}

/// Overloads empty Enter (otherwise a no-op) to dispatch all pre-start prepared messages;
/// subsequent messages send on normal Enter.
#[test]
fn a_chats_opening_messages_are_prepared_until_an_empty_enter_sends_them() {
    assert_eq!(
        message_enter_step(false, 0, "start the menu bar"),
        EnterStep::Prepare
    );
    assert_eq!(
        message_enter_step(false, 1, "and now the clock"),
        EnterStep::Prepare,
        "writing more into a chat that has not spoken prepares more, and sends nothing"
    );
    assert_eq!(
        message_enter_step(false, 2, ""),
        EnterStep::Start,
        "the empty field is what starts the conversation, however much is prepared"
    );
    assert_eq!(
        message_enter_step(false, 0, ""),
        EnterStep::Prepare,
        "an empty Enter with nothing prepared has nothing to send"
    );
    assert_eq!(
        message_enter_step(true, 0, "and now the clock"),
        EnterStep::Send,
        "a chat that has spoken sends what is written on the one Enter"
    );
    assert_eq!(
        message_enter_step(true, 1, ""),
        EnterStep::Send,
        "a prepared message a chat has already spoken never stands in the way of the next"
    );
}

/// Persists the prepared fleet before sending so a different window that later starts the opening
/// inherits the configured counts and models.
#[test]
fn the_chats_an_opening_starts_round_trip_through_the_store_and_clear_back() {
    let (_temporary, store) = test_chat_store();
    let uuid = "00000000000000000000000000000020";
    let only = |own: usize| PreparedFleet {
        own,
        also: Vec::new(),
    };
    assert_eq!(
        store.read_chat_fleet(uuid),
        PreparedFleet::default(),
        "a chat nobody gave a fleet to starts exactly itself"
    );
    store.write_chat_fleet(uuid, &only(4)).unwrap();
    assert_eq!(store.read_chat_fleet(uuid), only(4));
    assert_eq!(
        fs::read_to_string(store.starts_path(uuid)).unwrap(),
        "4",
        "an opening standing on its own model alone is still written as the one count \
         such a file always held"
    );
    store.write_chat_fleet(uuid, &only(0)).unwrap();
    assert_eq!(store.read_chat_fleet(uuid), only(0));
    assert_eq!(
        fs::read_to_string(store.starts_path(uuid)).unwrap(),
        "0",
        "removing the original model is an explicit durable choice"
    );
    let fleet = PreparedFleet {
        own: 3,
        also: vec![
            FleetEntry {
                agent: ChatAgent::chosen(AgentModel::CodexSol),
                chats: 3,
            },
            FleetEntry {
                agent: ChatAgent::Mixed,
                chats: 2,
            },
        ],
    };
    store.write_chat_fleet(uuid, &fleet).unwrap();
    assert_eq!(store.read_chat_fleet(uuid), fleet);
    // Starting the opening spends the fleet with it, and the sidecar
    // goes; clearing a cleared fleet is not an error.
    store
        .write_chat_fleet(uuid, &PreparedFleet::default())
        .unwrap();
    assert_eq!(store.read_chat_fleet(uuid), PreparedFleet::default());
    assert!(!store.starts_path(uuid).exists());
    store
        .write_chat_fleet(uuid, &PreparedFleet::default())
        .unwrap();
    store
        .write_chat_fleet(uuid, &only(MAX_PREPARED_STARTS + 30))
        .unwrap();
    assert_eq!(store.read_chat_fleet(uuid), only(MAX_PREPARED_STARTS));
    // A sidecar that cannot be read costs the chat its fleet and never
    // the chat: it reads as the one chat every opening starts.
    for content in [
        " \t \n".as_bytes(),
        b"seven",
        b"-3",
        &[0xff, 0xfe],
        br#"{"schema":9,"starts":3}"#,
        br#"{"starts":3}"#,
        br#"{"schema":1,"starts":3,"also":[{"agent":{"kind":"nobody"},"chats":2}]}"#,
    ] {
        seeddesk_atomic_file::write(store.starts_path(uuid), content).unwrap();
        assert_eq!(store.read_chat_fleet(uuid), PreparedFleet::default());
    }
    seeddesk_atomic_file::write(store.starts_path(uuid), b" 5 \n").unwrap();
    assert_eq!(
        store.read_chat_fleet(uuid),
        only(5),
        "a hand-written count reads as the number in it"
    );
    // A file too long to be a fleet does not hold one: what is read of it
    // is neither a count nor a record, so the chat starts exactly itself.
    seeddesk_atomic_file::write(
        store.starts_path(uuid),
        vec![b'7'; usize::try_from(MAX_CHAT_STARTS_FILE_BYTES).unwrap() + 8],
    )
    .unwrap();
    assert_eq!(store.read_chat_fleet(uuid), PreparedFleet::default());
    fs::remove_file(store.starts_path(uuid)).unwrap();
    std::os::unix::fs::symlink("/dev/null", store.starts_path(uuid)).unwrap();
    assert_eq!(store.read_chat_fleet(uuid), PreparedFleet::default());
}

#[test]
fn an_account_chosen_for_one_model_stays_with_that_model() {
    const SECOND: &str = "11111111111111111111111111111111";
    const THIRD: &str = "22222222222222222222222222222222";
    let mut accounts = StartAccounts::default();
    assert_eq!(accounts.account(AgentModel::ClaudeOpus), None);
    assert!(accounts.choose(AgentModel::ClaudeOpus, Some(SECOND.into())));
    assert!(accounts.choose(AgentModel::CodexSol, Some("default".into())));
    assert!(
        !accounts.choose(AgentModel::ClaudeOpus, Some(SECOND.into())),
        "choosing what is already chosen changes nothing"
    );
    assert_eq!(accounts.account(AgentModel::ClaudeOpus), Some(SECOND));
    assert_eq!(accounts.account(AgentModel::ClaudeSonnet), None);
    assert!(accounts.choose(AgentModel::ClaudeOpus, Some(THIRD.into())));
    assert_eq!(accounts.account(AgentModel::ClaudeOpus), Some(THIRD));
    assert_eq!(
        accounts.only(AgentModel::CodexSol).accounts,
        vec![StartAccount {
            model: AgentModel::CodexSol,
            account: "default".into(),
        }],
        "a chat started on one model carries that model's choice alone"
    );
    assert!(accounts.choose(AgentModel::ClaudeOpus, None));
    assert_eq!(accounts.account(AgentModel::ClaudeOpus), None);
    assert!(!accounts.choose(AgentModel::ClaudeOpus, None));
    assert_eq!(accounts.accounts.len(), 1);
}

/// Persists per-model account choices in a sidecar removed when all revert to Auto; unreadable or
/// invalid sidecars drop only the choice, never the chat.
#[test]
fn a_chats_start_accounts_round_trip_through_their_sidecar() {
    const SECOND: &str = "11111111111111111111111111111111";
    let (_temporary, store) = test_chat_store();
    let uuid = "00000000000000000000000000000021";
    assert_eq!(
        store.read_chat_start_accounts(uuid),
        StartAccounts::default()
    );
    let mut accounts = StartAccounts::default();
    accounts.choose(AgentModel::ClaudeOpus, Some(SECOND.into()));
    accounts.choose(AgentModel::CodexSol, Some("default".into()));
    store.write_chat_start_accounts(uuid, &accounts).unwrap();
    assert_eq!(store.read_chat_start_accounts(uuid), accounts);
    store
        .write_chat_start_accounts(uuid, &StartAccounts::default())
        .unwrap();
    assert!(!store.start_accounts_path(uuid).exists());
    assert_eq!(
        store.read_chat_start_accounts(uuid),
        StartAccounts::default()
    );
    store
        .write_chat_start_accounts(uuid, &StartAccounts::default())
        .unwrap();

    let record = |accounts: &str| {
        format!(r#"{{"schema":{CHAT_START_ACCOUNTS_SCHEMA},"accounts":{accounts}}}"#)
    };
    let opus = serde_json::to_string(&AgentModel::ClaudeOpus).unwrap();
    for content in [
        "".to_owned(),
        "[]".to_owned(),
        format!(r#"{{"schema":9,"accounts":[{{"model":{opus},"account":"default"}}]}}"#),
        record(r#"[{"model":"nobody","account":"default"}]"#),
        record(&format!(
            r#"[{{"model":{opus},"account":"default","extra":1}}]"#
        )),
    ] {
        seeddesk_atomic_file::write(store.start_accounts_path(uuid), content.as_bytes()).unwrap();
        assert_eq!(
            store.read_chat_start_accounts(uuid),
            StartAccounts::default(),
            "{content}"
        );
    }
    // What a list could never hold is dropped and the rest is kept: an
    // identity no account has, a model named twice, and a retired-provider
    // model whose provider keeps no accounts.
    let retired = serde_json::to_string(&AgentModel::CursorSol).unwrap();
    let entries = [
        format!(r#"{{"model":{opus},"account":"../elsewhere"}}"#),
        format!(r#"{{"model":{opus},"account":"{SECOND}"}}"#),
        format!(r#"{{"model":{opus},"account":"default"}}"#),
        format!(r#"{{"model":{retired},"account":"default"}}"#),
    ];
    seeddesk_atomic_file::write(
        store.start_accounts_path(uuid),
        record(&format!("[{}]", entries.join(","))).as_bytes(),
    )
    .unwrap();
    assert_eq!(
        store.read_chat_start_accounts(uuid).accounts,
        vec![StartAccount {
            model: AgentModel::ClaudeOpus,
            account: SECOND.into(),
        }]
    );
    fs::remove_file(store.start_accounts_path(uuid)).unwrap();
    std::os::unix::fs::symlink("/dev/null", store.start_accounts_path(uuid)).unwrap();
    assert_eq!(
        store.read_chat_start_accounts(uuid),
        StartAccounts::default()
    );
}

#[test]
fn duplicate_origin_fleet_rows_share_the_origin_models_allowance() {
    let origin = ChatAgent::chosen(AgentModel::CodexSol);
    let other = ChatAgent::chosen(AgentModel::ClaudeOpus);
    for (own, rows, expected) in [
        (8, vec![(origin, 8)], 8),
        (3, vec![(origin, 4)], 7),
        (3, vec![(origin, 2), (other, 8), (origin, 2)], 7),
        (3, vec![(other, 8), (origin, 4)], 7),
    ] {
        let fleet = PreparedFleet {
            own,
            also: rows
                .into_iter()
                .map(|(agent, chats)| FleetEntry { agent, chats })
                .collect(),
        };
        let normalized = fleet.normalized_for_origin(origin);
        assert_eq!(normalized.own, expected);
        assert_eq!(normalized.normalized_for_origin(origin), normalized);
        assert_eq!(
            fleet.with_origin(origin),
            Some((origin, normalized.clone()))
        );
        let copies = fleet.copies(origin);
        assert_eq!(
            1 + copies.iter().map(|entry| entry.chats).sum::<usize>(),
            normalized.total()
        );
        assert!(normalized.total() <= MAX_PREPARED_FLEET_CHATS);
        for agent in [origin, other] {
            let count = usize::from(agent == origin)
                + copies
                    .iter()
                    .filter(|entry| entry.agent == agent)
                    .map(|entry| entry.chats)
                    .sum::<usize>();
            assert!(count <= MAX_PREPARED_STARTS);
        }
    }
    let retarget = PreparedFleet {
        own: 0,
        also: vec![
            FleetEntry {
                agent: other,
                chats: 3,
            },
            FleetEntry {
                agent: origin,
                chats: 4,
            },
        ],
    };
    let (agent, fleet) = retarget.with_origin(origin).unwrap();
    assert_eq!(agent, other);
    assert_eq!(fleet.own, 3);
    assert_eq!(
        fleet.also,
        [FleetEntry {
            agent: origin,
            chats: 4
        }]
    );
}
