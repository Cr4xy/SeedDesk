use super::*;
use serde_json::{json, Value};

fn document() -> Value {
    let profile = |id, backend, provider, replaced| {
        json!({
            "id": id, "backend": backend,
            "unlock_pam_policy": "config/pam/seeddesk-unlock",
            "family": [{"id": id}],
            "releases": [{"id": id, "validated": true, "matches": [{"id": id}]}],
            "test_environment": [],
            "packages": {
                "crash-reports": {"name": provider, "replaces": replaced,
                    "alternatives": ["alternative-provider"]},
                "other": {"name": "other-provider"}
            }
        })
    };
    json!({"schema": 3, "needs": [
        {"id": "crash-reports", "tier": "install", "for": "crash reports"},
        {"id": "other", "tier": "development", "for": "another need"}
    ], "profiles": [
        profile("zeta", "dpkg", "provider-z", json!(["replaced-z", "replaced-a"])),
        profile("alpha", "dpkg", "provider-a", json!(["replaced-b"])),
        profile("duplicate-pair", "dpkg", "provider-a", json!(["replaced-b"])),
        profile("native", "pacman", "native-provider", json!([]))
    ]})
}

#[test]
fn projection_keeps_exact_primary_pairs_across_every_profile() {
    let mut document = document();
    // A replacement on an unrelated need is valid, but grants no restoration.
    document["profiles"][0]["packages"]["other"]["replaces"] = json!(["other-old"]);
    let pairs = replacements(&document.to_string()).unwrap();
    let expected = BTreeSet::from([
        ("provider-a".to_owned(), "replaced-b".to_owned()),
        ("provider-z".to_owned(), "replaced-a".to_owned()),
        ("provider-z".to_owned(), "replaced-z".to_owned()),
    ]);
    assert_eq!(pairs, expected);
    for pair in [
        ("provider-a", "replaced-a"),
        ("provider-z", "replaced-b"),
        ("alternative-provider", "replaced-z"),
        ("other-provider", "other-old"),
    ] {
        assert!(!pairs.contains(&(pair.0.to_owned(), pair.1.to_owned())));
    }
    // A release overriding the provider contributes its own pair, while the
    // family's mapping still serves its undeclared releases.
    let mut overridden = document.clone();
    overridden["profiles"][1]["releases"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"id": "alpha-2", "validated": false, "matches": [{"id": "alpha"}],
            "packages": {"crash-reports": {"name": "provider-b", "replaces": ["replaced-c"]}}}),
        );
    let with_release = replacements(&overridden.to_string()).unwrap();
    assert!(with_release.contains(&("provider-b".to_owned(), "replaced-c".to_owned())));
    assert!(with_release.is_superset(&expected));
    let generated = generate(&document.to_string()).unwrap();
    document["profiles"].as_array_mut().unwrap().reverse();
    assert_eq!(generate(&document.to_string()).unwrap(), generated);
    assert_eq!(generated, "const DECLARED: &[(&str, &str)] = &[\n    (\"provider-a\", \"replaced-b\"),\n    (\"provider-z\", \"replaced-a\"),\n    (\"provider-z\", \"replaced-z\"),\n];\n");
}

#[test]
fn generation_observes_changed_and_absent_declarations() {
    let mut document = document();
    let before = generate(&document.to_string()).unwrap();
    document["profiles"][0]["packages"]["crash-reports"]["name"] = json!("changed-provider");
    assert_ne!(generate(&document.to_string()).unwrap(), before);
    for profile in document["profiles"].as_array_mut().unwrap() {
        profile["packages"]["crash-reports"] = json!({"not_applicable": "not needed"});
    }
    assert!(replacements(&document.to_string()).unwrap().is_empty());
    assert_eq!(
        generate(&document.to_string()).unwrap(),
        "const DECLARED: &[(&str, &str)] = &[\n];\n"
    );
}

#[test]
fn generation_refuses_malformed_or_unsupported_unselected_declarations() {
    for (field, value) in [
        ("name", json!("-option")),
        ("name", json!("provider;command")),
        ("replaces", json!(["-option"])),
        ("replaces", json!(["replaced-b", "replaced-b"])),
        ("replaces", json!(["provider-a"])),
        ("replaces", Value::Null),
        ("unknown", json!(true)),
    ] {
        let mut document = document();
        document["profiles"][1]["packages"]["crash-reports"][field] = value;
        assert!(generate(&document.to_string()).is_err(), "{field}");
    }
    let mut document = document();
    document["profiles"][3]["packages"]["crash-reports"]["replaces"] = json!(["native-old"]);
    assert!(generate(&document.to_string()).is_err());
    assert!(generate("{\"schema\":2,\"schema\":2}").is_err());
    assert!(generate("not JSON").is_err());
}

#[test]
fn generation_keeps_the_shared_production_validation_contract() {
    let corpus: Value = serde_json::from_str(include_str!(
        "../../../config/host-profile-validation-corpus.json"
    ))
    .unwrap();
    for fixture in corpus.as_array().unwrap() {
        assert_eq!(
            generate(&fixture["document"].to_string()).is_ok(),
            fixture["valid"].as_bool().unwrap(),
            "{}",
            fixture["name"]
        );
    }
}
