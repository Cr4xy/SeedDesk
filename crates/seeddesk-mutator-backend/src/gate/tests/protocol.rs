use super::*;

fn test_timing_identity() -> crate::gate::timing::TimingIdentity {
    crate::gate::timing::TimingIdentity {
        attempt: "a".repeat(32),
        revision: "b".repeat(40),
        operation: "acceptance".to_owned(),
        admitted_ns: 1,
    }
}

fn diagnostic_op(
    operation: &str,
    vm_case: Option<&str>,
    command: Option<&str>,
) -> DiagnosticOperation {
    DiagnosticOperation {
        inputs: None,
        operation: operation.to_owned(),
        vm_case: vm_case.map(str::to_owned),
        vm_selection: None,
        command: command.map(str::to_owned),
        fresh_install: None,
    }
}

#[test]
fn fresh_gate_is_an_authenticated_acceptance_option_and_never_a_diagnostic_option() {
    let requested = AuthenticatedBuildRequest {
        fresh: true,
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance)
    };
    assert_broker_request_round_trips(&requested);
    let diagnostic = AuthenticatedBuildRequest {
        fresh: true,
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::VmLab { fault_twins: false })
    };
    assert!(authenticate_build_broker_request(
        &build_broker_request_for(TEST_CREDENTIAL, &diagnostic),
        TEST_CREDENTIAL
    )
    .is_none());
}

#[test]
fn build_broker_request_authenticates_one_fixed_operation() {
    assert_eq!(
        broker_make_arguments(
            BuildRequestKind::Acceptance,
            None,
            None,
            false,
            false,
            false
        ),
        ("check", vec!["check".to_owned()])
    );
    let credential = TEST_CREDENTIAL;
    validate_build_credential(credential).unwrap();
    let request = build_broker_request(credential, BuildRequestKind::Acceptance);
    assert_eq!(
        authenticate_build_broker_request(&request, credential),
        Some(AuthenticatedBuildRequest::plain(
            BuildRequestKind::Acceptance
        ))
    );

    for fault_twins in [false, true] {
        let kind = BuildRequestKind::VmLab { fault_twins };
        let lab_request = build_broker_request(credential, kind);
        assert_eq!(
            authenticate_build_broker_request(&lab_request, credential),
            Some(AuthenticatedBuildRequest::plain(kind)),
            "a VM lab build with and without fault twins is one exact operation each"
        );
        assert_eq!(
            broker_make_arguments(kind, None, None, false, false, false),
            ("vm-build", vec!["vm-build".to_owned()]),
            "the route is the broker's declaration, never a make variable"
        );
    }
    assert_ne!(
        build_broker_request(credential, BuildRequestKind::VmLab { fault_twins: false }),
        build_broker_request(credential, BuildRequestKind::VmLab { fault_twins: true })
    );

    for mode in VmTestMode::ALL {
        let kind = BuildRequestKind::FocusedVm(mode);
        let focused_request = build_broker_request(credential, kind);
        assert_eq!(
            authenticate_build_broker_request(&focused_request, credential),
            Some(AuthenticatedBuildRequest::plain(kind)),
            "each focused mode is one exact authenticated operation"
        );
        assert_eq!(VmTestMode::parse(mode.as_str()), Some(mode));
    }
    assert_eq!(VmTestMode::parse("everything"), None);

    let profile_requests = TestAllProfileMode::ALL.map(|mode| {
        let kind = BuildRequestKind::TestAllProfile(mode);
        let profile_request = build_broker_request(credential, kind);
        assert_eq!(
            authenticate_build_broker_request(&profile_request, credential),
            Some(AuthenticatedBuildRequest::plain(kind)),
            "each observer level is one exact diagnostic operation"
        );
        assert_ne!(profile_request, request);
        profile_request
    });
    assert_ne!(profile_requests[0], profile_requests[1]);
    assert_eq!(
        broker_make_arguments(
            BuildRequestKind::TestAllProfile(TestAllProfileMode::Light),
            None,
            None,
            false,
            false,
            false,
        ),
        ("test-all-profile", vec!["test-all-profile".to_owned()])
    );
    assert_eq!(
        broker_make_arguments(
            BuildRequestKind::TestAllProfile(TestAllProfileMode::Heavy),
            None,
            None,
            false,
            false,
            false,
        ),
        (
            "test-all-profile",
            vec![
                "test-all-profile".to_owned(),
                "PROFILE_MODE=heavy".to_owned()
            ]
        )
    );

    let mut wrong_credential = request.clone();
    *wrong_credential.last_mut().unwrap() = b'x';
    assert_eq!(
        authenticate_build_broker_request(&wrong_credential, credential),
        None
    );
    let mut second_operation = request.clone();
    second_operation.extend_from_slice(b"test-all\n");
    assert_eq!(
        authenticate_build_broker_request(&second_operation, credential),
        None
    );
    assert!(validate_build_credential("ABCDEF0123456789ABCDEF0123456789").is_err());
    assert!(validate_build_credential("short").is_err());
}

#[test]
fn focused_vm_case_round_trips_without_a_second_case_registry() {
    let vm_case = VmTestCase::parse("mutator-continuity").unwrap();
    let requested = AuthenticatedBuildRequest {
        vm_case: Some(vm_case.clone()),
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FocusedVm(VmTestMode::Full))
    };
    let request = assert_broker_request_round_trips(&requested);
    assert_eq!(
        broker_make_arguments(
            BuildRequestKind::FocusedVm(VmTestMode::Full),
            Some(&vm_case),
            None,
            false,
            false,
            false,
        ),
        (
            "test-vm",
            vec![
                "test-vm".to_owned(),
                "VM_MODE=full".to_owned(),
                "VM_CASE=mutator-continuity".to_owned(),
            ],
        )
    );

    for invalid in [
        "",
        "-shell",
        "shell-",
        "Shell",
        "shell_input",
        "shell--input",
        "a-command=surprise",
    ] {
        assert!(VmTestCase::parse(invalid).is_none(), "accepted {invalid:?}");
    }
    assert!(VmTestCase::parse(&"a".repeat(VM_TEST_CASE_MAX_BYTES + 1)).is_none());

    let mut malformed = request;
    malformed.extend_from_slice(b"another\n");
    assert_eq!(
        authenticate_build_broker_request(&malformed, TEST_CREDENTIAL),
        None
    );
}

/// Workspaces without a SeedDesk worktree send focused-VM repetitions and revision on the wire
/// because the staging script runs in a checkout the agent cannot write; round-trips with
/// script-matching rules and rejects client-invalid inputs.
#[test]
fn a_focused_vm_selection_round_trips_and_becomes_the_variables_a_person_types() {
    let credential = TEST_CREDENTIAL;
    let case = VmTestCase::parse("appearance").unwrap();
    let selection = VmTestSelection::from_assignments(
        [
            "VM_REPEAT=25",
            "VM_REPEAT_FIRST=3",
            "VM_PROFILE=narrow",
            "VM_SEED=ab",
            "VM_REVISION=HEAD^",
        ],
        Some(&case),
    )
    .unwrap();
    assert_eq!(
        selection.variables(),
        [
            "VM_REPEAT=25",
            "VM_REPEAT_FIRST=3",
            "VM_PROFILE=narrow",
            "VM_SEED=ab",
            "VM_REVISION=HEAD^",
        ]
    );
    for vm_case in [Some(case.clone()), None] {
        let selection = if vm_case.is_some() {
            selection.clone()
        } else {
            VmTestSelection::from_assignments(["VM_REVISION=HEAD^"], None).unwrap()
        };
        let requested = AuthenticatedBuildRequest {
            vm_case: vm_case.clone(),
            vm_selection: Some(selection.clone()),
            ..AuthenticatedBuildRequest::plain(BuildRequestKind::FocusedVm(VmTestMode::Desktop))
        };
        assert_broker_request_round_trips(&requested);
        // The broker hands make the revision it resolved, never the text.
        let resolved = selection.with_revision(Some("c".repeat(40)));
        let (target, arguments) = broker_make_arguments(
            BuildRequestKind::FocusedVm(VmTestMode::Desktop),
            vm_case.as_ref(),
            Some(&resolved),
            false,
            false,
            false,
        );
        assert_eq!(target, "test-vm");
        assert_eq!(
            arguments.last().unwrap(),
            &format!("VM_REVISION={}", "c".repeat(40))
        );
    }

    // The script's own sentences, before the broker is asked.
    for (assignments, case, sentence) in [
        (
            &["VM_REPEAT=0"][..],
            Some(&case),
            "VM_REPEAT must be a whole number from 1 through 64.",
        ),
        (
            &["VM_REPEAT=65"][..],
            Some(&case),
            "VM_REPEAT must be a whole number from 1 through 64.",
        ),
        (
            &["VM_REPEAT=07"][..],
            Some(&case),
            "VM_REPEAT must be a whole number from 1 through 64.",
        ),
        (
            &["VM_REPEAT=2", "VM_REPEAT_FIRST=x"][..],
            Some(&case),
            "VM_REPEAT_FIRST must be a whole number from 1 through 64.",
        ),
        (
            &["VM_REPEAT=2", "VM_PROFILE=Narrow"][..],
            Some(&case),
            "VM_PROFILE must name a declared machine profile.",
        ),
        (
            &["VM_REPEAT=2", "VM_SEED=AB"][..],
            Some(&case),
            "VM_SEED must be lowercase hexadecimal.",
        ),
        (
            &["VM_PROFILE=narrow"][..],
            Some(&case),
            "VM_PROFILE, VM_SEED, and VM_REPEAT_FIRST need VM_REPEAT.",
        ),
        (
            &["VM_REPEAT=2"][..],
            None,
            "VM_REPEAT needs the case to repeat: set VM_CASE.",
        ),
        (
            &["VM_REVISION=--output=x"][..],
            None,
            "VM_REVISION must name a commit reachable in this repository",
        ),
        (
            &["VM_COLOUR=blue"][..],
            None,
            "make test-vm takes no VM_COLOUR",
        ),
        (
            &["VM_SEED=ab", "VM_SEED=cd"][..],
            Some(&case),
            "VM_SEED is given twice",
        ),
    ] {
        let refused = VmTestSelection::from_assignments(assignments.iter().copied(), case)
            .unwrap_err()
            .to_string();
        assert!(refused.contains(sentence), "{assignments:?}: {refused}");
    }
    assert!(VmTestSelection::from_assignments(["VM_REPEAT="], None)
        .unwrap()
        .is_empty());

    // Nothing the client would have refused authenticates: an empty
    // selection, one the case does not allow, one that is no selection, or a
    // selection before its case.
    let wire = |lines: &[&str]| {
        format!(
            "{BUILD_BROKER_PROTOCOL_MAGIC}\n{credential}\nfocused_vm_desktop\n{}\n",
            lines.join("\n")
        )
        .into_bytes()
    };
    for lines in [
        &["{}"][..],
        &[r#"{"repeat":2}"#][..],
        &[r#"{"repeat":0}"#, "appearance"][..],
        &["appearance", r#"{"repeat":99}"#][..],
        &["appearance", r#"{"colour":"blue"}"#][..],
        &[r#"{"revision":"HEAD"}"#, "appearance"][..],
        &["appearance", "reload"][..],
        &["appearance", r#"{"revision":"HEAD"}"#, "more"][..],
    ] {
        assert_eq!(
            authenticate_build_broker_request(&wire(lines), credential),
            None,
            "{lines:?}"
        );
    }
    assert!(authenticate_build_broker_request(
        &wire(&["appearance", r#"{"repeat":2}"#]),
        credential
    )
    .is_some());
}

#[test]
fn build_broker_frames_preserve_channels_and_raw_wait_status() {
    let raw_status = std::process::ExitStatus::from_raw(37 << 8).into_raw();
    let mut frames = Vec::new();
    write_build_frame(&mut frames, BUILD_FRAME_STDOUT, b"standard output\n").unwrap();
    write_build_frame(&mut frames, BUILD_FRAME_HEARTBEAT, b"").unwrap();
    write_build_frame(&mut frames, BUILD_FRAME_STDERR, b"standard error\n").unwrap();
    write_build_frame(&mut frames, BUILD_FRAME_STATUS, &raw_status.to_be_bytes()).unwrap();

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let observed = relay_build_frames(frames.as_slice(), &mut stdout, &mut stderr).unwrap();
    assert_eq!(observed, raw_status);
    assert_eq!(stdout, b"standard output\n");
    assert_eq!(stderr, b"standard error\n");

    let mut oversized = vec![BUILD_FRAME_STDOUT];
    oversized.extend_from_slice(
        &u32::try_from(BUILD_BROKER_FRAME_MAX_BYTES + 1)
            .unwrap()
            .to_be_bytes(),
    );
    assert!(relay_build_frames(oversized.as_slice(), io::sink(), io::sink()).is_err());
}

#[test]
fn timing_frames_are_diagnostic_metadata_and_never_product_output() {
    let identity = test_timing_identity();
    let mut frames = Vec::new();
    write_build_frame(&mut frames, BUILD_FRAME_TIMING, b"invalid optional timing").unwrap();
    write_build_frame(
        &mut frames,
        BUILD_FRAME_TIMING,
        &serde_json::to_vec(&identity).unwrap(),
    )
    .unwrap();
    write_build_frame(&mut frames, BUILD_FRAME_STDOUT, b"gate output\n").unwrap();
    write_build_frame(&mut frames, BUILD_FRAME_STATUS, &0_i32.to_be_bytes()).unwrap();
    let mut observed = None;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    assert_eq!(
        crate::gate::protocol::relay_build_frames_observed(
            frames.as_slice(),
            &mut stdout,
            &mut stderr,
            &mut observed,
            &mut false,
        )
        .unwrap(),
        0
    );
    assert_eq!(observed.unwrap().attempt, identity.attempt);
    assert_eq!(stdout, b"gate output\n");
    assert!(stderr.is_empty());
}

#[test]
fn cancellation_metadata_must_match_the_attempt_and_preserves_failed_status() {
    for (attempt, expected) in [("c".repeat(32), false), ("a".repeat(32), true)] {
        let identity = test_timing_identity();
        let mut frames = Vec::new();
        write_build_frame(
            &mut frames,
            BUILD_FRAME_TIMING,
            &serde_json::to_vec(&identity).unwrap(),
        )
        .unwrap();
        write_build_frame(
            &mut frames,
            BUILD_FRAME_TIMING,
            &serde_json::to_vec(&crate::gate::timing::TimingCancellation {
                cancelled_attempt: attempt,
            })
            .unwrap(),
        )
        .unwrap();
        let status = 1_i32 << 8;
        write_build_frame(&mut frames, BUILD_FRAME_STATUS, &status.to_be_bytes()).unwrap();
        let mut cancelled = false;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            crate::gate::protocol::relay_build_frames_observed(
                frames.as_slice(),
                &mut stdout,
                &mut stderr,
                &mut None,
                &mut cancelled,
            )
            .unwrap(),
            status
        );
        assert_eq!(cancelled, expected);
        assert!(stdout.is_empty() && stderr.is_empty());
    }
}

#[test]
fn flake_gate_is_its_own_authenticated_operation_without_fresh_acceptance() {
    let credential = TEST_CREDENTIAL;
    let kind = BuildRequestKind::FlakeGate;
    let request = build_broker_request(credential, kind);
    assert_eq!(
        authenticate_build_broker_request(&request, credential)
            .unwrap()
            .kind,
        kind
    );
    assert_eq!(
        broker_make_arguments(kind, None, None, false, false, false),
        ("flake-gate", vec!["flake-gate".to_owned()])
    );
    let fresh = AuthenticatedBuildRequest {
        fresh: true,
        ..AuthenticatedBuildRequest::plain(kind)
    };
    assert!(authenticate_build_broker_request(
        &build_broker_request_for(credential, &fresh),
        credential
    )
    .is_none());
    assert_ne!(
        GateBubbleKind::FlakeSignedOff.palette(),
        GateBubbleKind::FlakePassed.palette()
    );
}

/// Profile and keep-going are typed options of the same acceptance. They
/// ride beside `fresh` in a fixed order and reach the sandboxed gate as the
/// same variables a person types; no diagnostic receives acceptance options.
#[test]
fn acceptance_options_ride_on_the_same_operation() {
    let credential = TEST_CREDENTIAL;
    for (fresh, profile, keep_going) in [
        (false, true, false),
        (true, true, false),
        (false, false, true),
        (true, false, true),
        (false, true, true),
        (true, true, true),
    ] {
        let requested = AuthenticatedBuildRequest {
            fresh,
            profile,
            keep_going,
            ..AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance)
        };
        assert_broker_request_round_trips(&requested);
    }
    // The observed acceptance is still `make check`, told which observer to keep.
    assert_eq!(
        broker_make_arguments(BuildRequestKind::Acceptance, None, None, true, false, false),
        (
            "check",
            vec!["check".to_owned(), "GATE_PROFILE=1".to_owned()]
        )
    );
    assert_eq!(
        broker_make_arguments(BuildRequestKind::Acceptance, None, None, true, true, false),
        (
            "check",
            vec![
                "check".to_owned(),
                "GATE_PROFILE=1".to_owned(),
                "KEEP_GOING=1".to_owned()
            ]
        )
    );
    // Options arrive in their declared order, once each, or not at all.
    for malformed in [
        "profile\nfresh\n",
        "fresh\nfresh\n",
        "profile\nprofile\n",
        "profile\nlight\n",
        "keep-going\nkeep-going\n",
        "keep-going\nprofile\n",
        "keep-going\nfresh\n",
    ] {
        let mut request = build_broker_request(credential, BuildRequestKind::Acceptance);
        request.extend_from_slice(malformed.as_bytes());
        assert_eq!(
            authenticate_build_broker_request(&request, credential),
            None,
            "{malformed:?}"
        );
    }
    // Diagnostics reject acceptance options; because a focused VM request's single extra line is
    // its case name, sending "profile" parses as a case named "profile" rather than an option.
    for kind in [
        BuildRequestKind::VmLab { fault_twins: false },
        BuildRequestKind::FlakeGate,
        BuildRequestKind::FocusedVm(VmTestMode::Vkms),
        BuildRequestKind::TestAllProfile(TestAllProfileMode::Light),
    ] {
        let observed = AuthenticatedBuildRequest {
            profile: true,
            ..AuthenticatedBuildRequest::plain(kind)
        };
        let authenticated = authenticate_build_broker_request(
            &build_broker_request_for(credential, &observed),
            credential,
        );
        assert!(
            authenticated
                .as_ref()
                .is_none_or(|request| !request.profile),
            "{kind:?}: {authenticated:?}"
        );
        if let Some(request) = authenticated {
            assert_eq!(request.kind, kind);
            assert_eq!(request.vm_case, VmTestCase::parse("profile"));
        }
    }
}

/// `make focused` hands the broker one command line, exactly as written:
/// quotes, `$`, newlines and all travel as one JSON string on one request
/// line, and only a request that is exactly that authenticates.
#[test]
fn a_focused_command_line_round_trips_exactly_and_nothing_else_authenticates_as_one() {
    let credential = TEST_CREDENTIAL;
    for line in [
        "./scripts/cargo.sh check -p seeddesk-mutator --all-targets".to_owned(),
        "make job ID=tests-mutator-frontend ONLY='frontend::tests::hosted' REPEAT=3".to_owned(),
        "cd apps/fixture-app && make build\nprintf '%s' \"$HOME\" \\\n\t; echo done".to_owned(),
        "x".repeat(FOCUSED_COMMAND_MAX_BYTES),
        // Every byte a control character: the longest a request can be.
        "\u{1}".repeat(FOCUSED_COMMAND_MAX_BYTES),
    ] {
        let requested = AuthenticatedBuildRequest::focused(FocusedCommand::parse(&line).unwrap());
        let request = assert_broker_request_round_trips(&requested);
        assert!(request.len() <= BUILD_BROKER_REQUEST_MAX_BYTES);
        let diagnostic = DiagnosticOperation::new(
            requested.kind,
            requested.vm_case.as_ref(),
            requested.vm_selection.as_ref(),
            requested.focused_command.as_ref(),
        )
        .expect("a diagnostic");
        assert_eq!(diagnostic.request().unwrap(), requested);
        assert!(diagnostic.describe().len() < 300 + 4);
    }
    for refused in ["", "   \n\t", "printf 'a\0b'"] {
        assert!(FocusedCommand::parse(refused).is_none(), "{refused:?}");
    }
    assert!(FocusedCommand::parse(&"x".repeat(FOCUSED_COMMAND_MAX_BYTES + 1)).is_none());
    let request = |tail: &str| {
        format!("{BUILD_BROKER_PROTOCOL_MAGIC}\n{credential}\nfocused_command\n{tail}").into_bytes()
    };
    for malformed in [
        "",
        "\"\"\n",
        "\"  \"\n",
        "make check\n",
        "[\"make\"]\n",
        "\"one\"\n\"two\"\n",
        "\"true\"\nfresh\n",
        "\"no newline\"",
    ] {
        assert_eq!(
            authenticate_build_broker_request(&request(malformed), credential),
            None,
            "{malformed:?}"
        );
    }
    // No other operation carries a command line.
    let mut vm = build_broker_request(credential, BuildRequestKind::FocusedVm(VmTestMode::Full));
    vm.extend_from_slice(b"\"make check\"\n");
    assert_eq!(authenticate_build_broker_request(&vm, credential), None);
}

/// The commands the sandbox's router runs in the checkout at once are exactly those that get no
/// source receipt: they reach no Cargo phase one could attribute.
#[test]
fn only_commands_that_may_compile_take_source_receipts() {
    use super::super::broker::operation::{
        takes_source_receipts, FOCUSED_COMMAND_ROUTER, LOCAL_MAINTENANCE_COMMANDS,
    };
    let arm = FOCUSED_COMMAND_ROUTER
        .strip_prefix("case \"$1\" in ")
        .and_then(|rest| rest.split_once(") "))
        .unwrap()
        .0;
    let routed = arm
        .split('|')
        .map(|command| command.trim_matches('\''))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(routed, LOCAL_MAINTENANCE_COMMANDS.into_iter().collect());
    for command in LOCAL_MAINTENANCE_COMMANDS
        .into_iter()
        .chain(["make footage-base", "make footage-base COMMIT=0123456"])
    {
        assert!(!takes_source_receipts(command), "{command}");
    }
    for command in [
        "./scripts/cargo.sh check -p seeddesk",
        "make job ID=tests-core",
        "make fmt && ./scripts/cargo.sh check",
    ] {
        assert!(takes_source_receipts(command), "{command}");
    }
}

/// What a parked wait keeps of a diagnostic is judged as a client's request
/// is: a record that names a gate, a case on a command, or a command on any
/// other operation asks for nothing.
#[test]
fn a_parked_diagnostic_is_read_back_only_as_a_request_a_client_could_make() {
    let command = FocusedCommand::parse("./scripts/cargo.sh test -p seeddesk-desktop").unwrap();
    let focused =
        DiagnosticOperation::new(BuildRequestKind::FocusedCommand, None, None, Some(&command))
            .expect("a diagnostic");
    assert_eq!(focused.title(), "Focused command");
    assert_eq!(
        focused.describe(),
        "focused command `./scripts/cargo.sh test -p seeddesk-desktop`"
    );
    let case = VmTestCase::parse("reload").unwrap();
    let vm = DiagnosticOperation::new(
        BuildRequestKind::FocusedVm(VmTestMode::Desktop),
        Some(&case),
        None,
        None,
    )
    .unwrap();
    assert_eq!(vm.describe(), "focused VM test (desktop mode, case reload)");
    // Its repetitions and revision are part of what it is, and of what it
    // says it is; the record is judged as the client's request was.
    let selection =
        VmTestSelection::from_assignments(["VM_REPEAT=4", "VM_REVISION=HEAD^"], Some(&case))
            .unwrap();
    let repeated = DiagnosticOperation::new(
        BuildRequestKind::FocusedVm(VmTestMode::Desktop),
        Some(&case),
        Some(&selection),
        None,
    )
    .unwrap();
    assert_eq!(
        repeated.describe(),
        "focused VM test (desktop mode, case reload, VM_REPEAT=4, VM_REVISION=HEAD^)"
    );
    assert_eq!(repeated.request().unwrap().vm_selection, Some(selection));
    let encoded = serde_json::to_string(&repeated).unwrap();
    assert_eq!(
        serde_json::from_str::<DiagnosticOperation>(&encoded).unwrap(),
        repeated
    );
    let mut unrepeatable = repeated.clone();
    unrepeatable.vm_case = None;
    assert!(
        unrepeatable.request().is_err(),
        "a repetition needs its case"
    );
    let mut misplaced = repeated;
    misplaced.operation = "focused_command".to_owned();
    misplaced.command = Some("true".to_owned());
    assert!(
        misplaced.request().is_err(),
        "only a focused VM test selects repetitions"
    );
    assert_eq!(
        vm.request()
            .unwrap()
            .vm_case
            .as_ref()
            .map(VmTestCase::as_str),
        Some("reload")
    );
    assert!(DiagnosticOperation::new(BuildRequestKind::Acceptance, None, None, None).is_none());
    assert!(DiagnosticOperation::new(BuildRequestKind::FlakeGate, None, None, None).is_none());
    for bogus in [
        diagnostic_op("acceptance", None, None),
        diagnostic_op("flake_gate", None, None),
        diagnostic_op("focused_command", None, None),
        diagnostic_op("focused_command", Some("reload"), Some("true")),
        diagnostic_op("vm_lab", None, Some("true")),
        diagnostic_op("focused_vm_desktop", Some("Not A Case"), None),
        diagnostic_op("everything", None, None),
    ] {
        assert!(bogus.validate().is_err(), "{bogus:?}");
    }
}

/// `make flake-gate KEEP_GOING=1`: the Flake Gate takes keep-going, and only
/// it, as its own typed option, and its sandbox runs the same variable a
/// person types.
#[test]
fn a_flake_gate_keeps_going_as_its_own_option() {
    let credential = TEST_CREDENTIAL;
    let requested = AuthenticatedBuildRequest {
        keep_going: true,
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FlakeGate)
    };
    assert_broker_request_round_trips(&requested);
    assert_eq!(
        authenticate_build_broker_request(
            &build_broker_request(credential, BuildRequestKind::FlakeGate),
            credential
        ),
        Some(AuthenticatedBuildRequest::plain(
            BuildRequestKind::FlakeGate
        ))
    );
    for (fresh, profile) in [(true, false), (false, true), (true, true)] {
        let requested = AuthenticatedBuildRequest {
            fresh,
            profile,
            keep_going: true,
            ..AuthenticatedBuildRequest::plain(BuildRequestKind::FlakeGate)
        };
        assert_eq!(
            authenticate_build_broker_request(
                &build_broker_request_for(credential, &requested),
                credential
            ),
            None,
            "fresh={fresh} profile={profile}"
        );
    }
    assert_eq!(
        broker_make_arguments(BuildRequestKind::FlakeGate, None, None, false, true, false),
        (
            "flake-gate",
            vec!["flake-gate".to_owned(), "KEEP_GOING=1".to_owned()]
        )
    );
    assert_eq!(
        broker_make_arguments(BuildRequestKind::FlakeGate, None, None, false, false, false),
        ("flake-gate", vec!["flake-gate".to_owned()])
    );
}

#[test]
fn a_full_repository_diagnostic_keeps_going_by_its_own_two_options() {
    let credential = TEST_CREDENTIAL;
    for mode in TestAllProfileMode::ALL {
        let kind = BuildRequestKind::TestAllProfile(mode);
        for vm_keep_going in [false, true] {
            let requested = AuthenticatedBuildRequest {
                keep_going: true,
                vm_keep_going,
                ..AuthenticatedBuildRequest::plain(kind)
            };
            assert!(requested.options_fit());
            assert_broker_request_round_trips(&requested);
            let (target, arguments) =
                broker_make_arguments(kind, None, None, false, true, vm_keep_going);
            assert_eq!(target, "test-all-profile");
            assert_eq!(
                arguments.contains(&"KEEP_GOING=1".to_owned()),
                requested.keep_going
            );
            assert_eq!(
                arguments.contains(&"VM_KEEP_GOING=1".to_owned()),
                vm_keep_going
            );
        }
        for malformed in [
            "vm-keep-going\n",
            "vm-keep-going\nkeep-going\n",
            "keep-going\nkeep-going\n",
            "keep-going\nvm-keep-going\nvm-keep-going\n",
            "profile\nkeep-going\n",
            "fresh\n",
        ] {
            let mut request = build_broker_request(credential, kind);
            request.extend_from_slice(malformed.as_bytes());
            assert_eq!(
                authenticate_build_broker_request(&request, credential),
                None,
                "{malformed:?}"
            );
        }
    }
    // The VM option belongs to this one operation, and only beside the other.
    for kind in [
        BuildRequestKind::Acceptance,
        BuildRequestKind::FlakeGate,
        BuildRequestKind::FocusedCommand,
    ] {
        let requested = AuthenticatedBuildRequest {
            keep_going: true,
            vm_keep_going: true,
            ..AuthenticatedBuildRequest::plain(kind)
        };
        assert!(!requested.options_fit(), "{kind:?}");
        assert_eq!(
            authenticate_build_broker_request(
                &build_broker_request_for(credential, &requested),
                credential
            ),
            None,
            "{kind:?}"
        );
    }

    let parse = |words: &[&str]| {
        AuthenticatedBuildRequest::test_all_profile(
            &words
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>(),
        )
        .map(|request| (request.kind, request.keep_going, request.vm_keep_going))
    };
    let light = BuildRequestKind::TestAllProfile(TestAllProfileMode::Light);
    let heavy = BuildRequestKind::TestAllProfile(TestAllProfileMode::Heavy);
    assert_eq!(parse(&[]), Some((light, false, false)));
    assert_eq!(parse(&["light"]), Some((light, false, false)));
    assert_eq!(parse(&["heavy"]), Some((heavy, false, false)));
    assert_eq!(parse(&["--keep-going"]), Some((light, true, false)));
    assert_eq!(
        parse(&["heavy", "--keep-going", "--vm-keep-going"]),
        Some((heavy, true, true))
    );
    for refused in [
        &["--vm-keep-going"][..],
        &["--keep-going", "heavy"],
        &["--keep-going", "--keep-going"],
        &["everything"],
    ] {
        assert_eq!(parse(refused), None, "{refused:?}");
    }
}

#[test]
fn keep_going_is_no_other_diagnostics_option() {
    let credential = TEST_CREDENTIAL;
    for kind in [
        BuildRequestKind::VmLab { fault_twins: false },
        BuildRequestKind::VmLab { fault_twins: true },
        BuildRequestKind::FocusedCommand,
        BuildRequestKind::FreshInstall,
    ]
    .into_iter()
    .chain(VmTestMode::ALL.map(BuildRequestKind::FocusedVm))
    {
        let requested = AuthenticatedBuildRequest {
            keep_going: true,
            ..AuthenticatedBuildRequest::plain(kind)
        };
        let found = authenticate_build_broker_request(
            &build_broker_request_for(credential, &requested),
            credential,
        );
        assert!(
            found.as_ref().is_none_or(|request| !request.keep_going),
            "{kind:?}: {found:?}"
        );
    }
}

#[test]
fn a_scheduler_question_carries_one_read_only_command_and_its_credential() {
    let credential = TEST_CREDENTIAL;
    let query = serde_json::json!({"command": "plan", "worktree": "/chat/SeedDesk", "base": ""});
    let request = scheduler_query_request(credential, &query);
    assert_eq!(
        authenticate_scheduler_query(&request, credential),
        Some(query.clone())
    );
    assert_eq!(
        authenticate_scheduler_query(&request, "fedcba9876543210fedcba9876543210"),
        None
    );
    assert_eq!(
        authenticate_scheduler_query(&request[..request.len() - 1], credential),
        None
    );
    let mut doubled = request.clone();
    doubled.extend_from_slice(b"{\"command\":\"status\"}\n");
    assert_eq!(authenticate_scheduler_query(&doubled, credential), None);
    assert_eq!(
        authenticate_scheduler_query(
            &build_broker_request(credential, BuildRequestKind::Acceptance),
            credential
        ),
        None
    );
    // Every read-only command is one; one that would change anything is not.
    for command in SCHEDULER_QUERY_COMMANDS {
        let query = serde_json::json!({"command": command});
        assert_eq!(
            authenticate_scheduler_query(&scheduler_query_request(credential, &query), credential),
            Some(query)
        );
    }
    for command in [
        "submit",
        "cancel",
        "run",
        "accept-repository",
        "record-first-build",
        "sign-off-flake",
        "prioritize",
    ] {
        let query = serde_json::json!({"command": command});
        assert_eq!(
            authenticate_scheduler_query(&scheduler_query_request(credential, &query), credential),
            None,
            "{command}"
        );
    }
}
