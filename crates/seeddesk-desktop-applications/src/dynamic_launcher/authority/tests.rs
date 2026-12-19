use super::*;

#[track_caller]
fn deferred(snapshot: AuthoritySnapshot, now: u64) -> Authority {
    Authority::restore_deferred(snapshot, now, "monotonic-epoch-1", Limits::default()).unwrap()
}

#[track_caller]
fn caller(principal: &str, bus: &str, launch: u64) -> AuthenticatedCaller {
    AuthenticatedCaller::new(
        RuntimeOwner::new(
            OwnerKey::new(principal.into(), "test-namespace".into()).unwrap(),
            bus.into(),
            ":1.42".into(),
            Some(DesktopApplicationInstance::Launch { serial: launch }),
            Some(ProcessBirth {
                pid: 100,
                start_ticks: 200,
            }),
        )
        .unwrap(),
        SourceBinding::new("installation-1".into(), "revision-1".into(), "a".repeat(64)).unwrap(),
    )
    .unwrap()
}

#[track_caller]
fn default_caller() -> AuthenticatedCaller {
    caller("principal-1", "bus-1", 1)
}

#[track_caller]
fn bumped_birth(base: &AuthenticatedCaller) -> AuthenticatedCaller {
    let mut reincarnated = base.clone();
    reincarnated
        .runtime
        .process_birth
        .as_mut()
        .unwrap()
        .start_ticks += 1;
    reincarnated
}

#[track_caller]
fn icon(id: &str, encoded_bytes: u64) -> IconRef {
    // Metadata only: the injected blob validator stands for actual PNG ownership.
    IconRef::new(
        id.into(),
        "b".repeat(64),
        encoded_bytes,
        64,
        "image/png".into(),
    )
    .unwrap()
}

#[track_caller]
fn request() -> PrepareRequest {
    PrepareRequest {
        presentation: Presentation {
            name: "Example launcher".into(),
            icon: icon("blob-1", 1024),
        },
        launcher_type: LauncherType::Application,
        target: None,
        editable_name: true,
        editable_icon: false,
    }
}

#[track_caller]
fn ticket(seed: u64) -> OpaqueTicket {
    OpaqueTicket::new(format!("ticket-{seed:016x}")).unwrap()
}

#[track_caller]
fn entropy(seed: u64) -> OpaqueToken {
    OpaqueToken::new(format!("entropy-{seed:016x}")).unwrap()
}

#[track_caller]
fn authority() -> Authority {
    Authority::new("monotonic-epoch-1".into(), Limits::default()).unwrap()
}

fn usage(prompts: usize, tokens: usize, icon_bytes: u64) -> Usage {
    Usage {
        prompts,
        tokens,
        icon_bytes,
    }
}

#[track_caller]
fn pending(
    state: &mut Authority,
    now: u64,
    caller: &AuthenticatedCaller,
    seed: u64,
) -> PendingPrompt {
    state
        .prepare(now, caller, ticket(seed), request(), 30_000)
        .unwrap()
}

#[track_caller]
fn approve(
    state: &mut Authority,
    now: u64,
    caller: &AuthenticatedCaller,
    prompt: &PendingPrompt,
    seed: u64,
    ttl: u64,
) -> Result<InstallGrant, Failure> {
    state.approve(
        now,
        caller,
        &prompt.id,
        prompt.request.presentation.clone(),
        entropy(seed),
        ttl,
    )
}

#[track_caller]
fn grant(state: &mut Authority, now: u64, caller: &AuthenticatedCaller, seed: u64) -> InstallGrant {
    let prompt = pending(state, now, caller, seed);
    approve(state, now, caller, &prompt, seed, 1000).unwrap()
}

#[track_caller]
fn consume_err(
    state: &mut Authority,
    now: u64,
    caller: &AuthenticatedCaller,
    token: &str,
) -> Failure {
    state.consume_install(now, caller, token).unwrap_err()
}

#[track_caller]
fn prepare_err(
    state: &mut Authority,
    now: u64,
    caller: &AuthenticatedCaller,
    seed: u64,
    req: PrepareRequest,
    ttl: u64,
) -> Failure {
    state
        .prepare(now, caller, ticket(seed), req, ttl)
        .unwrap_err()
}

#[track_caller]
fn restore(snapshot: AuthoritySnapshot, now: u64) -> Authority {
    Authority::restore(
        snapshot,
        now,
        "monotonic-epoch-1",
        Limits::default(),
        |_| true,
        |_| true,
    )
    .unwrap()
}

#[track_caller]
fn restore_err(snapshot: AuthoritySnapshot, now: u64, limits: Limits) -> Failure {
    Authority::restore(
        snapshot,
        now,
        "monotonic-epoch-1",
        limits,
        |_| true,
        |_| true,
    )
    .unwrap_err()
}

#[test]
fn deferred_records_cannot_prepare_approve_or_consume_before_revalidation() {
    let alpha = caller("alpha", "bus", 1);
    let mut original = authority();
    let granted = grant(&mut original, 10, &alpha, 1);
    let prompt = pending(&mut original, 20, &alpha, 2);
    let mut held = deferred(original.snapshot(), 30);
    let before = held.usage(None);
    assert!(held.requires_revalidation(&alpha.runtime));
    assert_eq!(
        consume_err(&mut held, 30, &alpha, granted.token.as_str()),
        Failure::RevalidationRequired
    );
    assert_eq!(
        approve(&mut held, 30, &alpha, &prompt, 3, 1000).unwrap_err(),
        Failure::RevalidationRequired
    );
    assert_eq!(
        prepare_err(&mut held, 30, &alpha, 4, request(), 1000),
        Failure::RevalidationRequired
    );
    assert_eq!(held.usage(None), before);
    assert_eq!(
        held.request_install_token(Some(&alpha)).unwrap_err(),
        Failure::AccessDenied
    );
    assert_eq!(held.install_grants()[0].deadline_ms, granted.deadline_ms);
}

#[test]
fn deferred_revalidation_keeps_other_owners_and_original_deadlines_and_serials() {
    let (alpha, beta) = (caller("alpha", "bus", 1), caller("beta", "bus", 2));
    let mut original = authority();
    let first = grant(&mut original, 10, &alpha, 1);
    let second = grant(&mut original, 20, &beta, 2);
    let mut held = deferred(original.snapshot(), 30);
    assert_eq!(
        held.revalidate_owner(40, &alpha, |_| true).unwrap(),
        Usage::default()
    );
    held.consume_install(40, &alpha, first.token.as_str())
        .unwrap();
    assert!(held.requires_revalidation(&beta.runtime));
    assert_eq!(
        consume_err(&mut held, 40, &beta, second.token.as_str()),
        Failure::RevalidationRequired
    );
    let replacement = grant(&mut held, 50, &alpha, 1);
    assert_ne!(
        replacement.token, first.token,
        "spent entropy cannot recreate a serial"
    );
    let mut next = deferred(held.snapshot(), 60);
    assert!(next.requires_revalidation(&alpha.runtime));
    next.revalidate_owner(60, &beta, |_| true).unwrap();
    assert_eq!(
        next.install_grants()
            .iter()
            .find(|g| g.caller == beta)
            .unwrap()
            .deadline_ms,
        second.deadline_ms
    );
    assert_eq!(
        consume_err(&mut next, second.deadline_ms, &beta, second.token.as_str()),
        Failure::UnknownToken
    );
    assert_eq!(next.install_grants().len(), 1);
}

#[test]
fn deferred_revalidation_revokes_changed_source_without_adopting_its_tokens() {
    let (alpha, beta) = (caller("alpha", "bus", 1), caller("beta", "bus", 2));
    let mut original = authority();
    let first = grant(&mut original, 10, &alpha, 1);
    grant(&mut original, 20, &beta, 2);
    let mut held = deferred(original.snapshot(), 30);
    let mut current = alpha.clone();
    current.source.source_revision = "new-revision".into();
    let removed = held
        .revalidate_owner(40, &current, |_| {
            panic!("changed source needs no icon authority")
        })
        .unwrap();
    assert_eq!(removed.tokens, 1);
    assert!(!held.requires_revalidation(&alpha.runtime));
    assert!(held.requires_revalidation(&beta.runtime));
    assert_eq!(
        consume_err(&mut held, 40, &current, first.token.as_str()),
        Failure::UnknownToken
    );
    assert_eq!(held.install_grants()[0].caller, beta);
}

#[test]
fn deferred_icon_validation_is_exact_and_scoped_to_the_fresh_runtime() {
    let (alpha, beta) = (caller("alpha", "bus", 1), caller("beta", "bus", 2));
    let mut original = authority();
    let first = grant(&mut original, 10, &alpha, 1);
    let mut changed = request();
    changed.presentation.icon = icon("missing-blob", 2048);
    original
        .prepare(20, &alpha, ticket(2), changed, 1000)
        .unwrap();
    grant(&mut original, 20, &beta, 3);
    let mut held = deferred(original.snapshot(), 30);
    let reincarnated = bumped_birth(&alpha);
    held.revalidate_owner(30, &reincarnated, |_| {
        panic!("foreign runtime has no blob claims")
    })
    .unwrap();
    assert!(held.requires_revalidation(&alpha.runtime));
    let removed = held
        .revalidate_owner(40, &alpha, |reference| {
            reference == &first.presentation.icon
        })
        .unwrap();
    assert_eq!((removed.prompts, removed.tokens), (1, 0));
    held.consume_install(40, &alpha, first.token.as_str())
        .unwrap();
    assert!(held.requires_revalidation(&beta.runtime));
    assert_eq!(held.install_grants()[0].caller, beta);
}

#[test]
fn deferred_loss_expiry_and_clock_rejection_never_restore_usable_authority() {
    let (alpha, beta) = (caller("alpha", "bus", 1), caller("beta", "bus", 2));
    let mut original = authority();
    let first = grant(&mut original, 10, &alpha, 1);
    grant(&mut original, 20, &beta, 2);
    let mut held = deferred(original.snapshot(), 30);
    assert_eq!(
        held.revalidate_owner(29, &alpha, |_| panic!(
            "clock rollback cannot validate blobs"
        ))
        .unwrap_err(),
        Failure::ClockMovedBackwards
    );
    assert!(held.requires_revalidation(&alpha.runtime));
    held.owner_lost(40, &alpha.runtime).unwrap();
    assert!(!held.requires_revalidation(&alpha.runtime));
    assert_eq!(
        consume_err(&mut held, 40, &alpha, first.token.as_str()),
        Failure::UnknownToken
    );
    held.expire(1020).unwrap();
    assert!(!held.requires_revalidation(&beta.runtime));
    assert_eq!(held.usage(None), Usage::default());
    let metadata = serde_json::to_string(&held.snapshot()).unwrap();
    assert!(
        !metadata.contains("deferred"),
        "reload serializes no usable permission bit"
    );
}

#[test]
fn deferred_records_continue_to_reserve_independent_generation_capacity() {
    let (alpha, beta, gamma) = (
        caller("alpha", "bus", 1),
        caller("beta", "bus", 2),
        caller("gamma", "bus", 3),
    );
    let mut original = authority();
    pending(&mut original, 10, &alpha, 1);
    pending(&mut original, 20, &alpha, 2);
    let mut held = deferred(original.snapshot(), 30);
    pending(&mut held, 30, &beta, 3);
    pending(&mut held, 30, &beta, 4);
    assert_eq!(
        prepare_err(&mut held, 30, &gamma, 5, request(), 1000),
        Failure::AtCapacity(Capacity::GenerationPrompts)
    );
    let removed = held.revalidate_owner(40, &alpha, |_| false).unwrap();
    assert_eq!(removed.prompts, 2);
    held.prepare(40, &gamma, ticket(5), request(), 1000)
        .unwrap();
    assert_eq!(held.usage(None).prompts, 3);
}

#[test]
fn constructors_validate_shapes_without_attesting_identity_or_blobs() {
    assert_eq!(
        OwnerKey::new(String::new(), "namespace".into()).unwrap_err(),
        Failure::InvalidOwner
    );
    assert_eq!(
        SourceBinding::new(
            "installation".into(),
            "revision".into(),
            "not-a-digest".into()
        )
        .unwrap_err(),
        Failure::InvalidSource
    );
    let owner = OwnerKey::new("merely-shaped-principal".into(), "namespace".into()).unwrap();
    for (sender, instance, birth) in [
        ("claimed.app.id", None, None),
        (
            ":1.1",
            Some(DesktopApplicationInstance::Launch { serial: 0 }),
            None,
        ),
        (
            ":1.1",
            Some(DesktopApplicationInstance::Process {
                pid: 5,
                start_ticks: 10,
            }),
            Some(ProcessBirth {
                pid: 5,
                start_ticks: 11,
            }),
        ),
    ] {
        assert_eq!(
            RuntimeOwner::new(owner.clone(), "bus".into(), sender.into(), instance, birth)
                .unwrap_err(),
            Failure::InvalidRuntime
        );
    }
    assert!(RuntimeOwner::new(owner, "bus".into(), ":1.1".into(), None, None).is_ok());
    // The constructor has no PNG bytes, process table or broker to attest.
    assert!(IconRef::new(
        "receipt".into(),
        "c".repeat(64),
        100,
        64,
        "image/png".into()
    )
    .is_ok());
    assert_eq!(
        IconRef::new(
            "receipt".into(),
            "c".repeat(64),
            MAX_ICON_INPUT_BYTES + 1,
            64,
            "image/png".into()
        )
        .unwrap_err(),
        Failure::InvalidIconReference
    );
}

#[test]
fn approval_edits_presentation_without_changing_verified_principal() {
    let mut state = authority();
    let caller = default_caller();
    let mut input = request();
    input.editable_icon = true;
    input.launcher_type = LauncherType::WebApplication;
    input.target = Some("https://example.test/path?q=1".into());
    let prompt = state.prepare(10, &caller, ticket(1), input, 1000).unwrap();
    assert!(!prompt.request.editable_icon);
    let mut selected = prompt.request.presentation.clone();
    selected.name = "Chosen shortcut name".into();
    let approved = state
        .approve(20, &caller, &prompt.id, selected.clone(), entropy(1), 1000)
        .unwrap();
    assert_eq!(approved.caller, caller);
    assert_eq!(approved.presentation, selected);
    assert_eq!(approved.launcher_type, LauncherType::WebApplication);
    assert_eq!(
        approved.target.as_deref(),
        Some("https://example.test/path?q=1")
    );
    assert_eq!(state.usage(None), usage(0, 1, 1024));
    let consumed = state
        .consume_install(30, &caller, approved.token.as_str())
        .unwrap();
    assert_eq!(consumed.caller.runtime.owner.principal_key, "principal-1");
    assert_eq!(consumed.presentation.name, "Chosen shortcut name");
    assert_eq!(consumed.launcher_type, LauncherType::WebApplication);
    assert_eq!(consumed.target, approved.target);
    assert_eq!(state.usage(None), Usage::default());
}

#[test]
fn immutable_presentation_rejects_disallowed_edits() {
    let mut state = authority();
    let caller = default_caller();
    let mut input = request();
    input.editable_name = false;
    let prompt = state.prepare(0, &caller, ticket(1), input, 1000).unwrap();
    let mut bad_name = prompt.request.presentation.clone();
    bad_name.name = "Unpermitted edit".into();
    let mut bad_icon = prompt.request.presentation.clone();
    bad_icon.icon.id = "other-receipt".into();
    for selected in [bad_name, bad_icon] {
        assert_eq!(
            state
                .approve(0, &caller, &prompt.id, selected, entropy(1), 1000)
                .unwrap_err(),
            Failure::NotEditable
        );
    }
    assert_eq!(
        (state.usage(None).prompts, state.usage(None).tokens),
        (1, 0)
    );
    assert!(approve(&mut state, 0, &caller, &prompt, 1, 1000).is_ok());
}

#[test]
fn replay_cannot_consume_twice_even_with_reused_entropy() {
    let mut state = authority();
    let caller = default_caller();
    let first = grant(&mut state, 0, &caller, 1);
    state
        .consume_install(1, &caller, first.token.as_str())
        .unwrap();
    assert_eq!(
        consume_err(&mut state, 1, &caller, first.token.as_str()),
        Failure::UnknownToken
    );
    let mut state = restore(state.snapshot(), 1);
    let next_prompt = pending(&mut state, 1, &caller, 2);
    let next = approve(&mut state, 1, &caller, &next_prompt, 1, 1000).unwrap();
    assert_ne!(first.token, next.token);
    assert_eq!(
        consume_err(&mut state, 2, &caller, first.token.as_str()),
        Failure::UnknownToken
    );
    state
        .consume_install(2, &caller, next.token.as_str())
        .unwrap();
}

#[test]
fn expiry_uses_exact_absolute_deadlines_and_caps_lifetime() {
    let caller = default_caller();
    let mut before = authority();
    let prompt = pending(&mut before, 100, &caller, 1);
    let approved = approve(&mut before, 200, &caller, &prompt, 1, MAX_TOKEN_LIFETIME_MS).unwrap();
    assert_eq!(approved.deadline_ms, 300_200);
    assert_eq!(before.next_deadline(), Some(300_200));
    assert!(before
        .consume_install(300_199, &caller, approved.token.as_str())
        .is_ok());
    let mut exact = authority();
    let approved = grant(&mut exact, 100, &caller, 1);
    assert_eq!(
        consume_err(&mut exact, 1100, &caller, approved.token.as_str()),
        Failure::UnknownToken
    );
    assert_eq!(exact.next_deadline(), None);
    assert_eq!(exact.usage(None), Usage::default());
    let prompt = exact
        .prepare(1200, &caller, ticket(2), request(), 10)
        .unwrap();
    assert_eq!(exact.next_deadline(), Some(1210));
    assert_eq!(
        approve(&mut exact, 1210, &caller, &prompt, 2, 1000).unwrap_err(),
        Failure::UnknownPrompt
    );
    for (now, ttl, expected) in [
        (1210, 0, Failure::InvalidLifetime),
        (1210, MAX_TOKEN_LIFETIME_MS + 1, Failure::InvalidLifetime),
        (u64::MAX, 1, Failure::DeadlineOverflow),
    ] {
        assert_eq!(
            prepare_err(&mut exact, now, &caller, 3, request(), ttl),
            expected
        );
    }
    let prompt = pending(&mut exact, 1210, &caller, 3);
    for ttl in [0, MAX_TOKEN_LIFETIME_MS + 1] {
        assert_eq!(
            approve(&mut exact, 1210, &caller, &prompt, 3, ttl).unwrap_err(),
            Failure::InvalidLifetime
        );
    }
    assert_eq!(exact.usage(None).prompts, 1);
}

#[test]
fn wrong_owner_and_malformed_tokens_preserve_rightful_grants() {
    let mut state = authority();
    let rightful = default_caller();
    let approved = grant(&mut state, 0, &rightful, 1);
    for wrong in [
        caller("principal-2", "bus-1", 1),
        caller("principal-1", "bus-2", 1),
        caller("principal-1", "bus-1", 2),
    ] {
        assert_eq!(
            state
                .cancel(1, &wrong.runtime, &approved.prompt_id)
                .unwrap_err(),
            Failure::WrongOwner
        );
        assert_eq!(
            consume_err(&mut state, 1, &wrong, approved.token.as_str()),
            Failure::WrongOwner
        );
    }
    assert_eq!(
        consume_err(
            &mut state,
            1,
            &bumped_birth(&rightful),
            approved.token.as_str()
        ),
        Failure::WrongOwner
    );
    for malformed in [
        "",
        "short",
        "0000000000000000.entropy-0000000000000001",
        "ffffffffffffffff.short",
    ] {
        assert_eq!(
            consume_err(&mut state, 1, &rightful, malformed),
            Failure::InvalidToken
        );
    }
    assert_eq!(state.usage(None).tokens, 1);
    assert!(state
        .consume_install(2, &rightful, approved.token.as_str())
        .is_ok());
}

#[test]
fn owner_loss_revokes_only_transient_exact_owner() {
    let mut state = authority();
    let lost = default_caller();
    let survivor = caller("principal-1", "bus-1", 2);
    let approved = grant(&mut state, 0, &lost, 1);
    let pending_lost = pending(&mut state, 0, &lost, 2);
    let pending_survivor = pending(&mut state, 0, &survivor, 3);
    assert_eq!(
        state.owner_lost(1, &lost.runtime).unwrap(),
        usage(1, 1, 2048)
    );
    assert_eq!(state.pending_prompts(), &[pending_survivor]);
    assert_eq!(
        consume_err(&mut state, 1, &lost, approved.token.as_str()),
        Failure::UnknownToken
    );
    assert_eq!(
        approve(&mut state, 1, &lost, &pending_lost, 2, 1000).unwrap_err(),
        Failure::UnknownPrompt
    );
    assert_eq!(state.usage(None), usage(1, 0, 1024));
    // A prior consumed grant is already outside this transient state.
    let committed = grant(&mut state, 1, &survivor, 4);
    let consumed = state
        .consume_install(1, &survivor, committed.token.as_str())
        .unwrap();
    state.owner_lost(2, &survivor.runtime).unwrap();
    assert_eq!(consumed.presentation.name, "Example launcher");
}

#[test]
fn cross_bus_sender_collisions_never_share_authorization() {
    let mut state = authority();
    let first_bus = default_caller();
    let second_bus = caller("principal-1", "bus-2", 1);
    assert_eq!(
        first_bus.runtime.unique_sender,
        second_bus.runtime.unique_sender
    );
    let first = grant(&mut state, 0, &first_bus, 1);
    let second = grant(&mut state, 0, &second_bus, 2);
    assert_eq!(
        consume_err(&mut state, 1, &second_bus, first.token.as_str()),
        Failure::WrongOwner
    );
    assert_eq!(state.bus_lost(1, "bus-1").unwrap().tokens, 1);
    assert_eq!(
        consume_err(&mut state, 1, &first_bus, first.token.as_str()),
        Failure::UnknownToken
    );
    assert!(state
        .consume_install(1, &second_bus, second.token.as_str())
        .is_ok());
}

#[test]
fn cancellation_and_late_completion_cannot_restore_approval() {
    let mut state = authority();
    let caller = default_caller();
    let old = pending(&mut state, 0, &caller, 1);
    assert!(state.cancel(1, &caller.runtime, &old.id).unwrap());
    let replacement = pending(&mut state, 1, &caller, 1);
    assert_ne!(old.id, replacement.id);
    assert!(!state.cancel(2, &caller.runtime, &old.id).unwrap());
    assert_eq!(
        approve(&mut state, 2, &caller, &old, 1, 1000).unwrap_err(),
        Failure::UnknownPrompt
    );
    assert_eq!(state.usage(None).prompts, 1);
    let approved = approve(&mut state, 2, &caller, &replacement, 1, 1000).unwrap();
    assert!(state.cancel(3, &caller.runtime, &replacement.id).unwrap());
    assert_eq!(
        consume_err(&mut state, 3, &caller, approved.token.as_str()),
        Failure::UnknownToken
    );
    assert_eq!(
        approve(&mut state, 3, &caller, &replacement, 1, 1000).unwrap_err(),
        Failure::UnknownPrompt
    );
    assert_eq!(state.usage(None), Usage::default());
}

#[test]
fn duplicate_tickets_and_tokens_leave_capacity_recoverable() {
    let mut state = authority();
    let caller = default_caller();
    let first = pending(&mut state, 0, &caller, 1);
    assert_eq!(
        prepare_err(&mut state, 0, &caller, 1, request(), 1000),
        Failure::DuplicateTicket
    );
    let first = approve(&mut state, 0, &caller, &first, 1, 1000).unwrap();
    assert_eq!(
        prepare_err(&mut state, 0, &caller, 1, request(), 1000),
        Failure::DuplicateTicket
    );
    let second = pending(&mut state, 0, &caller, 2);
    assert_eq!(
        approve(&mut state, 0, &caller, &second, 1, 1000).unwrap_err(),
        Failure::DuplicateToken
    );
    assert_eq!(state.usage(None), usage(1, 1, 2048));
    state
        .consume_install(1, &caller, first.token.as_str())
        .unwrap();
    let second = approve(&mut state, 1, &caller, &second, 1, 1000).unwrap();
    assert_eq!(state.usage(None), usage(0, 1, 1024));
    assert_ne!(first.token, second.token);
}

#[test]
fn per_owner_and_generation_prompt_limits_are_independent() {
    let mut state = authority();
    let first = default_caller();
    let same_owner = caller("principal-1", "bus-2", 2);
    pending(&mut state, 0, &first, 1);
    pending(&mut state, 0, &same_owner, 2);
    assert_eq!(
        prepare_err(&mut state, 0, &first, 3, request(), 1000),
        Failure::AtCapacity(Capacity::OwnerPrompts)
    );
    let second = caller("principal-2", "bus-1", 3);
    pending(&mut state, 0, &second, 3);
    pending(&mut state, 0, &second, 4);
    let third = caller("principal-3", "bus-1", 4);
    assert_eq!(
        prepare_err(&mut state, 0, &third, 5, request(), 1000),
        Failure::AtCapacity(Capacity::GenerationPrompts)
    );
    state.owner_lost(1, &same_owner.runtime).unwrap();
    pending(&mut state, 1, &third, 5);
    assert_eq!(state.usage(None).prompts, 4);
}

#[test]
fn per_owner_and_generation_token_limits_hold_completed_work() {
    let mut state = authority();
    let first = default_caller();
    for seed in 1..=4 {
        grant(&mut state, 0, &first, seed);
    }
    let waiting = pending(&mut state, 0, &first, 5);
    assert_eq!(
        approve(&mut state, 0, &first, &waiting, 5, 1000).unwrap_err(),
        Failure::AtCapacity(Capacity::OwnerTokens)
    );
    let first_token = state.install_grants()[0].token.clone();
    state
        .consume_install(1, &first, first_token.as_str())
        .unwrap();
    approve(&mut state, 1, &first, &waiting, 5, 1000).unwrap();
    for owner in 2..=4 {
        let other = caller(&format!("principal-{owner}"), "bus-1", owner);
        for offset in 0..4 {
            grant(&mut state, 1, &other, owner * 10 + offset);
        }
    }
    assert_eq!(state.usage(None).tokens, 16);
    let fifth = caller("principal-5", "bus-1", 5);
    let waiting = pending(&mut state, 1, &fifth, 50);
    assert_eq!(
        approve(&mut state, 1, &fifth, &waiting, 50, 1000).unwrap_err(),
        Failure::AtCapacity(Capacity::GenerationTokens)
    );
    assert_eq!(state.usage(None).prompts, 1);
    state.owner_lost(2, &first.runtime).unwrap();
    approve(&mut state, 2, &fifth, &waiting, 50, 1000).unwrap();
    assert_eq!(state.usage(None).tokens, 13);
}

#[test]
fn retained_icon_budget_spans_pending_and_completed_work() {
    let mut state = authority();
    let caller = default_caller();
    let mut large = request();
    large.presentation.icon = icon("blob-large", MAX_ICON_INPUT_BYTES);
    let first = state
        .prepare(0, &caller, ticket(1), large.clone(), 1000)
        .unwrap();
    let second = state
        .prepare(0, &caller, ticket(2), large.clone(), 1000)
        .unwrap();
    let first = approve(&mut state, 0, &caller, &first, 1, 1000).unwrap();
    assert_eq!(state.usage(None).icon_bytes, 8 * 1024 * 1024);
    assert_eq!(
        prepare_err(&mut state, 0, &caller, 3, large.clone(), 1000),
        Failure::AtCapacity(Capacity::OwnerIconBytes)
    );
    state
        .consume_install(1, &caller, first.token.as_str())
        .unwrap();
    let third = state.prepare(1, &caller, ticket(3), large, 1000).unwrap();
    assert_eq!(state.usage(None).icon_bytes, 8 * 1024 * 1024);
    state.cancel(1, &caller.runtime, &second.id).unwrap();
    state.cancel(1, &caller.runtime, &third.id).unwrap();
    assert_eq!(state.usage(None), Usage::default());
}

#[test]
fn generation_icon_budget_is_separate_from_owner_budget() {
    let limits = Limits {
        owner_icon_bytes: 1500,
        generation_icon_bytes: 2500,
        ..Limits::default()
    };
    let mut state = Authority::new("epoch".into(), limits).unwrap();
    let (first, second, third) = (
        default_caller(),
        caller("principal-2", "bus-1", 2),
        caller("principal-3", "bus-1", 3),
    );
    let a = pending(&mut state, 0, &first, 1);
    pending(&mut state, 0, &second, 2);
    assert_eq!(
        prepare_err(&mut state, 0, &third, 3, request(), 1000),
        Failure::AtCapacity(Capacity::GenerationIconBytes)
    );
    state.cancel(1, &first.runtime, &a.id).unwrap();
    pending(&mut state, 1, &third, 3);
    assert_eq!(state.usage(None).icon_bytes, 2048);
}

#[test]
fn changed_installation_revision_and_recipe_revoke_own_consent() {
    let original = default_caller();
    let mut installation = original.clone();
    installation.source.installation_key = "installation-2".into();
    let mut revision = original.clone();
    revision.source.source_revision = "revision-2".into();
    let mut recipe = original.clone();
    recipe.source.recipe_digest = "d".repeat(64);
    for changed in [installation, revision, recipe] {
        assert_eq!(changed.runtime.owner, original.runtime.owner);
        let mut state = authority();
        let approved = grant(&mut state, 0, &original, 1);
        assert_eq!(
            consume_err(&mut state, 1, &changed, approved.token.as_str()),
            Failure::SourceChanged
        );
        assert_eq!(
            consume_err(&mut state, 1, &original, approved.token.as_str()),
            Failure::UnknownToken
        );
        let waiting = pending(&mut state, 1, &original, 2);
        assert_eq!(
            approve(&mut state, 2, &changed, &waiting, 2, 1000).unwrap_err(),
            Failure::SourceChanged
        );
        pending(&mut state, 2, &original, 3);
        grant(&mut state, 2, &original, 4);
        assert_eq!(
            state
                .reconcile(3, |facts| facts == &changed, |_| true)
                .unwrap(),
            usage(1, 1, 2048)
        );
        assert_eq!(state.usage(None), Usage::default());
    }
}

#[test]
fn compatible_reload_preserves_exact_facts_and_absolute_deadlines() {
    let mut state = authority();
    let caller = default_caller();
    let waiting = pending(&mut state, 100, &caller, 1);
    let prompt = pending(&mut state, 100, &caller, 2);
    let mut selected = prompt.request.presentation;
    selected.name = "Selected before reload".into();
    let approved = state
        .approve(200, &caller, &prompt.id, selected.clone(), entropy(2), 1000)
        .unwrap();
    let encoded = serde_json::to_vec(&state.snapshot()).unwrap();
    let snapshot = serde_json::from_slice(&encoded).unwrap();
    let mut state = Authority::restore(
        snapshot,
        500,
        "monotonic-epoch-1",
        Limits::default(),
        |facts| facts == &caller,
        |receipt| receipt == &selected.icon,
    )
    .unwrap();
    assert_eq!(state.pending_prompts(), &[waiting]);
    assert_eq!(state.install_grants(), std::slice::from_ref(&approved));
    assert_eq!(state.next_deadline(), Some(1200));
    assert_eq!(
        state
            .consume_install(1199, &caller, approved.token.as_str())
            .unwrap()
            .presentation,
        selected
    );
    let reloaded = restore(state.snapshot(), 1200);
    assert_eq!(reloaded.next_deadline(), Some(30_100));
}

#[test]
fn reload_discards_dead_owners_stale_sources_and_missing_icons() {
    let mut state = authority();
    let (alive, dead, old_source) = (
        default_caller(),
        caller("principal-2", "bus-1", 2),
        caller("principal-3", "bus-1", 3),
    );
    grant(&mut state, 0, &alive, 1);
    pending(&mut state, 0, &dead, 2);
    grant(&mut state, 0, &old_source, 3);
    let mut missing = request();
    missing.presentation.icon.id = "lost-blob".into();
    state.prepare(0, &alive, ticket(4), missing, 1000).unwrap();
    let state = Authority::restore(
        state.snapshot(),
        1,
        "monotonic-epoch-1",
        Limits::default(),
        |facts| facts == &alive,
        |receipt| receipt.id != "lost-blob",
    )
    .unwrap();
    assert_eq!(state.usage(None), usage(0, 1, 1024));
    assert_eq!(state.install_grants()[0].caller, alive);
    let expired = restore(state.snapshot(), 1000);
    assert_eq!(expired.usage(None), Usage::default());
}

#[test]
fn reload_rejects_schema_epoch_clock_and_malformed_records() {
    let mut state = authority();
    let caller = default_caller();
    grant(&mut state, 100, &caller, 1);
    let snapshot = state.snapshot();
    for (bad, now) in [
        (
            AuthoritySnapshot {
                version: 99,
                ..snapshot.clone()
            },
            100,
        ),
        (
            AuthoritySnapshot {
                clock_epoch: "other-epoch".into(),
                ..snapshot.clone()
            },
            100,
        ),
        (snapshot.clone(), 99),
    ] {
        assert_eq!(
            restore_err(bad, now, Limits::default()),
            Failure::IncompatibleSnapshot
        );
    }
    let mut bad_sender = snapshot.clone();
    bad_sender.tokens[0].caller.runtime.unique_sender = "not-unique".into();
    let mut bad_deadline = snapshot.clone();
    bad_deadline.tokens[0].deadline_ms = 100 + MAX_TOKEN_LIFETIME_MS + 1;
    let mut bad_bytes = snapshot;
    bad_bytes.tokens[0].presentation.icon.encoded_bytes = u64::MAX;
    for malformed in [bad_sender, bad_deadline, bad_bytes] {
        assert_eq!(
            restore_err(malformed, 100, Limits::default()),
            Failure::InvalidSnapshot
        );
    }
}

#[test]
fn reload_rejects_duplicate_ids_and_enforces_current_limits() {
    let mut state = authority();
    let caller = default_caller();
    grant(&mut state, 0, &caller, 1);
    grant(&mut state, 0, &caller, 2);
    let mut duplicate = state.snapshot();
    duplicate.tokens.push(duplicate.tokens[0].clone());
    assert_eq!(
        restore_err(duplicate, 0, Limits::default()),
        Failure::InvalidSnapshot
    );
    let limits = Limits {
        owner_tokens: 1,
        ..Limits::default()
    };
    assert_eq!(
        restore_err(state.snapshot(), 0, limits),
        Failure::AtCapacity(Capacity::OwnerTokens)
    );
    let kept_token = state.install_grants()[0].token.clone();
    let kept_caller = caller.clone();
    let mut snapshot = state.snapshot();
    snapshot.tokens[1].caller.source.source_revision = "obsolete-revision".into();
    let state = Authority::restore(
        snapshot,
        0,
        "monotonic-epoch-1",
        limits,
        |facts| facts == &kept_caller,
        |_| true,
    )
    .unwrap();
    assert_eq!(state.install_grants()[0].token, kept_token);
    assert_eq!(state.usage(None).tokens, 1);
}

#[test]
fn ordinary_approval_never_enables_trusted_bypass() {
    let mut state = authority();
    let caller = default_caller();
    for target in [None, Some(&caller)] {
        assert_eq!(
            state.request_install_token(target).unwrap_err(),
            Failure::AccessDenied
        );
    }
    let approved = grant(&mut state, 0, &caller, 1);
    assert_eq!(
        state.request_install_token(Some(&caller)).unwrap_err(),
        Failure::AccessDenied
    );
    state
        .consume_install(1, &caller, approved.token.as_str())
        .unwrap();
    let state = restore(state.snapshot(), 2);
    for target in [Some(&caller), None] {
        assert_eq!(
            state.request_install_token(target).unwrap_err(),
            Failure::AccessDenied
        );
    }
}

#[test]
fn snapshot_is_metadata_only_and_debug_output_is_content_free() {
    let mut state = authority();
    let caller = caller("sensitive-principal", "private-bus", 1);
    let mut input = request();
    input.presentation.icon.encoded_bytes = MAX_ICON_INPUT_BYTES;
    let prompt = state.prepare(0, &caller, ticket(1), input, 1000).unwrap();
    let encoded = serde_json::to_vec(&state.snapshot()).unwrap();
    assert!(encoded.len() < 2048);
    for output in [
        format!("{caller:?}"),
        format!("{prompt:?}"),
        format!("{:?}", state.snapshot()),
        format!("{state:?}"),
    ] {
        for forbidden in [
            "sensitive-principal",
            "private-bus",
            "Example launcher",
            ticket(1).as_str(),
        ] {
            assert!(!output.contains(forbidden));
        }
    }
}

#[test]
fn clock_rollback_and_sequence_exhaustion_preserve_pending_work() {
    let mut state = authority();
    let caller = default_caller();
    let waiting = pending(&mut state, 100, &caller, 1);
    assert_eq!(state.expire(99).unwrap_err(), Failure::ClockMovedBackwards);
    assert_eq!(
        state.cancel(99, &caller.runtime, &waiting.id).unwrap_err(),
        Failure::ClockMovedBackwards
    );
    let mut snapshot = state.snapshot();
    snapshot.next_serial = u64::MAX;
    let mut state = restore(snapshot, 100);
    assert_eq!(
        approve(&mut state, 100, &caller, &waiting, 1, 1000).unwrap_err(),
        Failure::SequenceExhausted
    );
    assert_eq!(
        prepare_err(&mut state, 100, &caller, 2, request(), 1000),
        Failure::SequenceExhausted
    );
    assert_eq!(state.pending_prompts(), &[waiting]);
}

#[test]
fn target_and_presentation_validation_precedes_consent() {
    let caller = default_caller();
    let mut state = authority();
    for target in [
        "file:///tmp/example",
        "http:///missing-host",
        "https://user:secret@example.test/",
        "https://example.test/\n",
        "https://example.test\\path",
    ] {
        let mut input = request();
        input.launcher_type = LauncherType::WebApplication;
        input.target = Some(target.into());
        assert_eq!(
            prepare_err(&mut state, 0, &caller, 1, input, 1000),
            Failure::InvalidTarget
        );
    }
    let mut input = request();
    input.presentation.name = "\n".into();
    assert_eq!(
        prepare_err(&mut state, 0, &caller, 1, input, 1000),
        Failure::InvalidPresentation
    );
    assert_eq!(state.usage(None), Usage::default());
}
