use super::*;
use serde_json::{json, Value};

fn document() -> Value {
    let profile = |id, backend, provider, replaced| {
        json!({
            "id": id, "backend": backend,
            "unlock_pam_policy": "root/config/pam/seeddesk-unlock",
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

fn schema_fixture() -> Value {
    json!({
        "schema": 3,
        "about": "fixture",
        "needs": [
            {"id": "crash-reports", "tier": "install", "for": "crash reports"},
            {"id": "compiler", "tier": "install", "for": "compiler"},
            {"id": "dev-tool", "tier": "development", "for": "development tool"}
        ],
        "profiles": [
            {
                "id": "ubuntu",
                "backend": "dpkg",
                "unlock_pam_policy": "root/config/pam/seeddesk-unlock",
                "family": [{"id": "ubuntu"}, {"id": "linuxmint", "id_like": "ubuntu"}],
                "releases": [
                    {"id": "ubuntu-24.04", "validated": true, "matches": [{"id": "ubuntu", "version_id": "24.04"}]}
                ],
                "test_environment": ["pkgconf"],
                "capabilities": {
                    "apparmor": {"available": true},
                    "missing-feature": {"available": false, "reason": "not shipped"}
                },
                "packages": {
                    "crash-reports": {"name": "systemd-coredump", "minimum_version": "1:255.4-1ubuntu8~beta1"},
                    "compiler": {"name": "gcc", "alternatives": ["clang"], "native_dependency": "gcc"},
                    "dev-tool": {"name": "pkgconf"}
                }
            },
            {
                "id": "arch",
                "backend": "pacman",
                "unlock_pam_policy": "root/config/pam/seeddesk-unlock",
                "family": [{"id": "arch"}],
                "releases": [
                    {"id": "arch", "validated": true, "matches": [{"id": "arch"}]}
                ],
                "test_environment": [],
                "packages": {
                    "crash-reports": {"name": "systemd", "minimum_version": "1:255.4-1", "native_dependency": "systemd"},
                    "compiler": {"gap": "not yet mapped"},
                    "dev-tool": {"not_applicable": "bundled"}
                }
            },
            {
                "id": "fedora",
                "backend": "dnf",
                "unlock_pam_policy": "root/config/pam/seeddesk-unlock",
                "family": [{"id": "fedora"}],
                "releases": [
                    {"id": "fedora-43", "validated": true, "matches": [{"id": "fedora", "version_id": "43"}]}
                ],
                "test_environment": [],
                "packages": {
                    "crash-reports": {"name": "systemd-udev", "minimum_version": "1:256.1-2.fc43"},
                    "compiler": {"name": "gcc-c++", "native_dependency": "gcc-c++"},
                    "dev-tool": {"name": "pkgconf-pkg-config"}
                }
            }
        ]
    })
}

#[test]
fn schema_validation_accepts_every_valid_profile_variation() {
    let base = schema_fixture();
    assert!(generate(&base.to_string()).is_ok(), "base valid");

    let mut no_about = base.clone();
    no_about.as_object_mut().unwrap().remove("about");
    assert!(generate(&no_about.to_string()).is_ok(), "optional about");

    let mut no_caps = base.clone();
    no_caps["profiles"][0]
        .as_object_mut()
        .unwrap()
        .remove("capabilities");
    assert!(
        generate(&no_caps.to_string()).is_ok(),
        "optional capabilities"
    );

    let mut with_override = base.clone();
    with_override["profiles"][0]["releases"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "mint-22",
            "validated": false,
            "matches": [{"id": "linuxmint", "id_like": "ubuntu", "version_id_prefix": "22."}],
            "packages": {"compiler": {"name": "gcc-13"}}
        }));
    assert!(
        generate(&with_override.to_string()).is_ok(),
        "family release override"
    );
}

type SchemaMutation = (&'static str, fn(&mut Value));

#[test]
fn schema_validation_refuses_malformed_top_level_needs_and_profiles() {
    let cases: &[SchemaMutation] = &[
        ("schema-bool", |d| d["schema"] = json!(true)),
        ("schema-float", |d| d["schema"] = json!(3.0)),
        ("schema-unknown", |d| d["schema"] = json!(2)),
        ("document-unknown", |d| d["extra"] = json!(1)),
        ("about-null", |d| d["about"] = Value::Null),
        ("about-object", |d| d["about"] = json!({})),
        ("about-list", |d| d["about"] = json!([])),
        ("about-number", |d| d["about"] = json!(1)),
        ("needs-empty", |d| d["needs"] = json!([])),
        ("needs-null", |d| d["needs"] = Value::Null),
        ("needs-object", |d| d["needs"] = json!({})),
        ("need-non-object", |d| d["needs"][0] = json!("bad")),
        ("need-id-invalid", |d| d["needs"][0]["id"] = json!("Bad ID")),
        ("need-id-null", |d| d["needs"][0]["id"] = Value::Null),
        ("need-id-missing", |d| {
            d["needs"][0].as_object_mut().unwrap().remove("id");
        }),
        ("need-unknown", |d| d["needs"][0]["extra"] = json!(1)),
        ("need-repeat", |d| {
            let dup = d["needs"][0].clone();
            d["needs"].as_array_mut().unwrap().push(dup);
        }),
        ("tier-unknown", |d| d["needs"][0]["tier"] = json!("other")),
        ("need-purpose-blank", |d| {
            d["needs"][0]["for"] = json!("   ")
        }),
        ("profiles-empty", |d| d["profiles"] = json!([])),
        ("profile-non-object", |d| d["profiles"][0] = json!("bad")),
        ("profile-id-invalid", |d| {
            d["profiles"][0]["id"] = json!("Bad ID")
        }),
        ("profile-unknown", |d| d["profiles"][0]["extra"] = json!(1)),
        ("profile-repeat", |d| {
            let dup = d["profiles"][0].clone();
            d["profiles"].as_array_mut().unwrap().push(dup);
        }),
        ("profile-matches-in-schema-3", |d| {
            d["profiles"][0]["matches"] = json!([{"id": "ubuntu"}])
        }),
        ("backend-unknown", |d| {
            d["profiles"][0]["backend"] = json!("apk")
        }),
        ("backend-null", |d| {
            d["profiles"][0]["backend"] = Value::Null
        }),
        ("pam-missing", |d| {
            d["profiles"][0]
                .as_object_mut()
                .unwrap()
                .remove("unlock_pam_policy");
        }),
        ("pam-null", |d| {
            d["profiles"][0]["unlock_pam_policy"] = Value::Null
        }),
        ("pam-absolute", |d| {
            d["profiles"][0]["unlock_pam_policy"] = json!("/etc/pam.d/x")
        }),
        ("pam-traversal", |d| {
            d["profiles"][0]["unlock_pam_policy"] = json!("root/config/../x")
        }),
        ("pam-dot", |d| {
            d["profiles"][0]["unlock_pam_policy"] = json!("root/./config/pam/x")
        }),
        ("pam-empty-component", |d| {
            d["profiles"][0]["unlock_pam_policy"] = json!("root//config/pam/x")
        }),
        ("pam-wrong-root", |d| {
            d["profiles"][0]["unlock_pam_policy"] = json!("etc/pam.d/x")
        }),
    ];
    for &(name, mutate) in cases {
        let mut doc = schema_fixture();
        mutate(&mut doc);
        assert!(generate(&doc.to_string()).is_err(), "{name}");
    }
}

#[test]
fn schema_validation_refuses_malformed_packages_capabilities_and_releases() {
    let cases: &[SchemaMutation] = &[
        ("minimum-null", |d| {
            d["profiles"][0]["packages"]["crash-reports"]["minimum_version"] = Value::Null
        }),
        ("minimum-number", |d| {
            d["profiles"][0]["packages"]["crash-reports"]["minimum_version"] = json!(1)
        }),
        ("minimum-invalid-dpkg", |d| {
            d["profiles"][0]["packages"]["crash-reports"]["minimum_version"] = json!("1.0_bad")
        }),
        ("minimum-invalid-pacman", |d| {
            d["profiles"][1]["packages"]["crash-reports"]["minimum_version"] = json!("1.0 bad")
        }),
        ("minimum-invalid-rpm", |d| {
            d["profiles"][2]["packages"]["crash-reports"]["minimum_version"] = json!("1.0 bad")
        }),
        ("minimum-pacman-only-on-dnf", |d| {
            d["profiles"][2]["packages"]["crash-reports"]["minimum_version"] = json!("1.0/2")
        }),
        ("mapping-missing-need", |d| {
            d["profiles"][0]["packages"]
                .as_object_mut()
                .unwrap()
                .remove("dev-tool");
        }),
        ("mapping-extra-need", |d| {
            d["profiles"][0]["packages"]["unknown-need"] = json!({"name": "pkg"})
        }),
        ("mapping-null", |d| {
            d["profiles"][0]["packages"]["compiler"] = Value::Null
        }),
        ("mapping-unknown", |d| {
            d["profiles"][0]["packages"]["compiler"]["extra"] = json!(true)
        }),
        ("mapping-name-option", |d| {
            d["profiles"][0]["packages"]["compiler"]["name"] = json!("-flag")
        }),
        ("mapping-rpm-name-option", |d| {
            d["profiles"][2]["packages"]["compiler"]["name"] = json!("-flag")
        }),
        ("mapping-pacman-only-name-on-dnf", |d| {
            d["profiles"][2]["packages"]["compiler"]["name"] = json!("pkg@1")
        }),
        ("mapping-alternative-null", |d| {
            d["profiles"][0]["packages"]["compiler"]["alternatives"] = json!([null])
        }),
        ("mapping-repeated-alternative", |d| {
            d["profiles"][0]["packages"]["compiler"]["alternatives"] = json!(["clang", "clang"])
        }),
        ("mapping-purpose-null", |d| {
            d["profiles"][0]["packages"]["compiler"]["for"] = Value::Null
        }),
        ("consolidated-conflicting-minima", |d| {
            d["profiles"][0]["packages"]["compiler"] =
                json!({"name": "systemd-coredump", "minimum_version": "2.0"});
        }),
        ("gap-empty", |d| {
            d["profiles"][1]["packages"]["compiler"] = json!({"gap": " "})
        }),
        ("gap-plus-name", |d| {
            d["profiles"][1]["packages"]["compiler"] = json!({"name": "gcc", "gap": "missing"})
        }),
        ("not-applicable-empty", |d| {
            d["profiles"][1]["packages"]["dev-tool"] = json!({"not_applicable": ""})
        }),
        ("not-applicable-null", |d| {
            d["profiles"][1]["packages"]["dev-tool"] = json!({"not_applicable": null})
        }),
        ("not-applicable-plus-name", |d| {
            d["profiles"][1]["packages"]["dev-tool"] =
                json!({"name": "pkgconf", "not_applicable": "x"})
        }),
        ("not-applicable-plus-gap", |d| {
            d["profiles"][1]["packages"]["dev-tool"] = json!({"gap": "x", "not_applicable": "y"})
        }),
        ("native-dependency-empty", |d| {
            d["profiles"][1]["packages"]["crash-reports"]["native_dependency"] = json!("")
        }),
        ("native-dependency-null", |d| {
            d["profiles"][1]["packages"]["crash-reports"]["native_dependency"] = Value::Null
        }),
        ("native-dependency-wrong-type", |d| {
            d["profiles"][1]["packages"]["crash-reports"]["native_dependency"] = json!(1)
        }),
        ("native-dependency-unsafe-name", |d| {
            d["profiles"][1]["packages"]["crash-reports"]["native_dependency"] = json!("-opt")
        }),
        ("native-dependency-deb-invalid", |d| {
            d["profiles"][0]["packages"]["compiler"]["native_dependency"] = json!("Bad_Name")
        }),
        ("native-dependency-dnf-invalid", |d| {
            d["profiles"][2]["packages"]["compiler"]["native_dependency"] = json!("bad name")
        }),
        ("native-dependency-with-gap", |d| {
            d["profiles"][1]["packages"]["compiler"]["native_dependency"] = json!("gcc")
        }),
        ("native-dependency-with-not-applicable", |d| {
            d["profiles"][1]["packages"]["dev-tool"]["native_dependency"] = json!("pkgconf")
        }),
        ("replaces-on-dnf", |d| {
            d["profiles"][2]["packages"]["crash-reports"]["replaces"] = json!(["old-pkg"])
        }),
        ("environment-unmapped", |d| {
            d["profiles"][0]["test_environment"] = json!(["missing"])
        }),
        ("environment-repeat", |d| {
            d["profiles"][0]["test_environment"] = json!(["pkgconf", "pkgconf"])
        }),
        ("environment-null", |d| {
            d["profiles"][0]["test_environment"] = Value::Null
        }),
        ("capabilities-null", |d| {
            d["profiles"][0]["capabilities"] = Value::Null
        }),
        ("capability-id-invalid", |d| {
            d["profiles"][0]["capabilities"]["Bad Cap"] = json!({"available": true})
        }),
        ("capability-no-reason", |d| {
            d["profiles"][0]["capabilities"]["missing-feature"] = json!({"available": false})
        }),
        ("capability-present-reason", |d| {
            d["profiles"][0]["capabilities"]["apparmor"] =
                json!({"available": true, "reason": "extra"})
        }),
        ("capability-blank-reason", |d| {
            d["profiles"][0]["capabilities"]["missing-feature"] =
                json!({"available": false, "reason": "   "})
        }),
        ("capability-int-bool", |d| {
            d["profiles"][0]["capabilities"]["apparmor"] = json!({"available": 1})
        }),
        ("family-empty", |d| d["profiles"][0]["family"] = json!([])),
        ("family-missing", |d| {
            d["profiles"][0].as_object_mut().unwrap().remove("family");
        }),
        ("family-rule-unknown-field", |d| {
            d["profiles"][0]["family"] = json!([{"id": "ubuntu", "extra": "x"}])
        }),
        ("family-rule-blank-id", |d| {
            d["profiles"][0]["family"] = json!([{"id": "  "}])
        }),
        ("family-rule-null-id-like", |d| {
            d["profiles"][0]["family"] = json!([{"id_like": null}])
        }),
        ("family-member-in-two-profiles", |d| {
            d["profiles"][1]["family"] = json!([{"id": "ubuntu"}])
        }),
        ("family-member-repeated", |d| {
            d["profiles"][0]["family"] = json!([{"id": "ubuntu"}, {"id": "ubuntu"}])
        }),
        ("releases-empty", |d| {
            d["profiles"][0]["releases"] = json!([])
        }),
        ("releases-missing", |d| {
            d["profiles"][0].as_object_mut().unwrap().remove("releases");
        }),
        ("release-unknown-field", |d| {
            d["profiles"][0]["releases"][0]["extra"] = json!(true)
        }),
        ("release-id-invalid", |d| {
            d["profiles"][0]["releases"][0]["id"] = json!("Bad Release")
        }),
        ("release-id-repeat", |d| {
            let dup = d["profiles"][0]["releases"][0].clone();
            d["profiles"][0]["releases"]
                .as_array_mut()
                .unwrap()
                .push(dup);
        }),
        ("release-validated-missing", |d| {
            d["profiles"][0]["releases"][0]
                .as_object_mut()
                .unwrap()
                .remove("validated");
        }),
        ("release-validated-string", |d| {
            d["profiles"][0]["releases"][0]["validated"] = json!("yes")
        }),
        ("release-matches-empty", |d| {
            d["profiles"][0]["releases"][0]["matches"] = json!([])
        }),
        ("match-id-missing", |d| {
            d["profiles"][0]["releases"][0]["matches"] = json!([{"version_id": "24.04"}])
        }),
        ("match-unknown", |d| {
            d["profiles"][0]["releases"][0]["matches"][0]["extra"] = json!("x")
        }),
        ("match-blank", |d| {
            d["profiles"][0]["releases"][0]["matches"][0]["id"] = json!("  ")
        }),
        ("match-null-optional", |d| {
            d["profiles"][0]["releases"][0]["matches"][0]["version_id"] = Value::Null
        }),
        ("match-two-version-rules", |d| {
            d["profiles"][0]["releases"][0]["matches"][0]["version_id_prefix"] = json!("24.")
        }),
        ("release-match-outside-family", |d| {
            d["profiles"][0]["releases"][0]["matches"] = json!([{"id": "debian"}])
        }),
        ("release-match-without-family-id-like", |d| {
            d["profiles"][1]["releases"][0]["matches"] =
                json!([{"id": "manjaro", "id_like": "arch"}])
        }),
        ("release-override-unknown-need", |d| {
            d["profiles"][0]["releases"][0]["packages"] = json!({"unknown": {"name": "pkg"}})
        }),
        ("release-override-empty", |d| {
            d["profiles"][0]["releases"][0]["packages"] = json!({})
        }),
        ("release-override-null", |d| {
            d["profiles"][0]["releases"][0]["packages"] = Value::Null
        }),
        ("release-override-invalid-name", |d| {
            d["profiles"][0]["releases"][0]["packages"] = json!({"compiler": {"name": "-bad"}})
        }),
        ("release-override-breaks-test-environment", |d| {
            d["profiles"][0]["releases"][0]["packages"] =
                json!({"dev-tool": {"not_applicable": "absent"}})
        }),
        ("release-from-unknown", |d| {
            d["profiles"][0]["family"][0]["release_from"] = json!("unknown")
        }),
        ("release-from-null", |d| {
            d["profiles"][0]["family"][0]["release_from"] = Value::Null
        }),
    ];
    for (name, mutate) in cases {
        let mut doc = schema_fixture();
        mutate(&mut doc);
        assert!(generate(&doc.to_string()).is_err(), "{name}");
    }
}
