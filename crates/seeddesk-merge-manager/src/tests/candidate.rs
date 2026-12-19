use super::*;

/// Confirmation must echo the exact candidate, activation token, and an allowed build commit
/// (either SeedDesk's or an asset repository's whose apps the preview replaced); any other build is
/// refused.
#[test]
fn typed_active_confirmation_requires_exact_echoed_identity() {
    let build_id = "b".repeat(40);
    let builds = [build_id.clone()];
    let confirmed_json = |candidate_id: &str, build_id: &str| {
        serde_json::json!({
            "status": "confirmed",
            "version": GENERATION_CONTROL_VERSION,
            "candidate_id": candidate_id,
            "build_id": build_id,
            "activation_token": TEST_ACTIVATION_TOKEN,
        })
        .to_string()
    };
    validate_active_confirmation(
        &confirmed_json(TEST_CANDIDATE_ID, &build_id),
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        &builds,
    )
    .unwrap();

    assert!(validate_active_confirmation(
        &confirmed_json(&"d".repeat(64), &build_id),
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        &builds,
    )
    .is_err());
    assert!(validate_active_confirmation(
        &confirmed_json(TEST_CANDIDATE_ID, &"a".repeat(40)),
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        &builds,
    )
    .is_err());
    // A preview of one asset repository's apps is activated under that
    // repository's commit, which the proposal carries beside SeedDesk's.
    let repository_commit = "e".repeat(40);
    let repository_build = confirmed_json(TEST_CANDIDATE_ID, &repository_commit);
    validate_active_confirmation(
        &repository_build,
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        &[build_id, repository_commit],
    )
    .unwrap();
    assert!(validate_active_confirmation(
        &repository_build,
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        &builds,
    )
    .is_err());
    let rejected = serde_json::json!({
        "status": "rejected",
        "version": GENERATION_CONTROL_VERSION,
        "reason": "another reload replaced this activation",
    });
    assert!(validate_active_confirmation(
        &rejected.to_string(),
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        &builds,
    )
    .is_err());
}

#[test]
fn content_identity_rejects_opaque_or_uppercase_ids() {
    validate_content_id(&"a".repeat(64)).unwrap();
    assert!(validate_content_id(&"A".repeat(64)).is_err());
    assert!(validate_content_id("550e8400-e29b-41d4-a716-446655440000").is_err());
}
