use serde_json::Value;

use super::expanded;

/// The fixture `scripts/test_job_model.py` answers too
/// (`tests/vm/test_test_jobs.py`), so the gate and the Mutator read one
/// declaration as one set of jobs.
const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/app_job_template_fixture.json"
));

#[test]
fn a_standard_declaration_stands_for_the_jobs_the_gate_reads_from_it() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let path = fixture["path"].as_str().unwrap();
    let answer = expanded(&fixture["root"], path, fixture["app"].clone()).unwrap();
    assert_eq!(answer, fixture["expected"]);
}

#[test]
fn theme_standard_jobs_use_the_same_qualified_ids_and_inputs_as_the_gate() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    for case in fixture["themes"].as_array().unwrap() {
        let answer = expanded(
            &fixture["theme_root"],
            case["path"].as_str().unwrap(),
            serde_json::json!({"standard_jobs": {"kind": "theme"}}),
        )
        .unwrap();
        assert_eq!(answer["jobs"], case["expected_jobs"]);
    }
}

#[test]
fn a_theme_package_declares_no_jobs_or_groups_of_its_own() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let path = fixture["themes"][0]["path"].as_str().unwrap();
    for document in fixture["refused_theme_documents"].as_array().unwrap() {
        let error = expanded(&fixture["theme_root"], path, document.clone())
            .expect_err("a theme package's own jobs or groups must be refused");
        assert!(format!("{error:#}").contains("declares no"), "{error:#}");
    }
}

#[test]
fn repository_apps_keep_their_input_check_but_join_no_builtin_payload_group() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let answer = expanded(
        &fixture["root"],
        "app-repositories/example/demo/TestJobDefinitions.json",
        fixture["app"].clone(),
    )
    .unwrap();
    assert!(answer["groups"].get("builtin-app-payloads").is_none());
    let jobs = answer["jobs"].as_array().unwrap();
    assert_eq!(
        jobs.iter()
            .find(|job| job["id"] == "build-app-demo")
            .unwrap()["built_when_needed"],
        true
    );
    assert_eq!(
        jobs.iter()
            .find(|job| job["id"] == "check-production-app-demo")
            .unwrap()["checks_inputs_of"],
        "build-app-demo"
    );
}

#[test]
fn checked_build_host_needs_use_the_same_identifier_rule_as_the_gate() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let path = fixture["path"].as_str().unwrap();
    for case in fixture["need_identifier_cases"].as_array().unwrap() {
        let mut app = fixture["app"].clone();
        app["standard_jobs"]["host_needs"] = case["value"].clone();
        let result = expanded(&fixture["root"], path, app);
        assert_eq!(
            result.is_ok(),
            case["accepted"].as_bool().unwrap(),
            "{case}"
        );
        if let Err(error) = result {
            assert!(format!("{error:#}").contains("host_needs"), "{error:#}");
        }
    }
    let mut app = fixture["app"].clone();
    app["standard_jobs"]["host_needs"] = serde_json::json!(["3d-library"]);
    assert!(expanded(&fixture["root"], path, app).is_ok());
}

#[test]
fn native_build_and_test_runtime_needs_reach_separate_job_families() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let mut app = fixture["app"].clone();
    let path = fixture["path"].as_str().unwrap();
    let answer = expanded(&fixture["root"], path, app.clone()).unwrap();
    for job in answer["jobs"].as_array().unwrap() {
        match job["id"].as_str().unwrap() {
            "build-rust-app-demo"
            | "build-app-demo"
            | "check-production-app-demo"
            | "clippy-app-demo" => {
                assert_eq!(job["host_needs"], app["standard_jobs"]["host_needs"]);
            }
            "tests-app-demo-bin" | "tests-app-demo-probe" => {
                assert_eq!(job["host_needs"], app["standard_jobs"]["test_host_needs"]);
            }
            _ => assert!(job.get("host_needs").is_none()),
        }
    }
    app["standard_jobs"]
        .as_object_mut()
        .unwrap()
        .remove("host_needs");
    let answer = expanded(&fixture["root"], path, app).unwrap();
    for job in answer["jobs"].as_array().unwrap() {
        if job["id"] != "tests-app-demo-bin" && job["id"] != "tests-app-demo-probe" {
            assert!(job.get("host_needs").is_none());
        }
    }
}

#[test]
fn test_runtime_host_needs_use_the_same_identifier_rule_as_the_gate() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let path = fixture["path"].as_str().unwrap();
    for case in fixture["need_identifier_cases"].as_array().unwrap() {
        let mut app = fixture["app"].clone();
        app["standard_jobs"]["test_host_needs"] = case["value"].clone();
        let result = expanded(&fixture["root"], path, app);
        assert_eq!(
            result.is_ok(),
            case["accepted"].as_bool().unwrap(),
            "{case}"
        );
        if let Err(error) = result {
            assert!(
                format!("{error:#}").contains("test_host_needs"),
                "{error:#}"
            );
        }
    }
    let mut app = fixture["app"].clone();
    app["standard_jobs"]["test_host_needs"] = serde_json::json!(["3d-library"]);
    assert!(expanded(&fixture["root"], path, app.clone()).is_ok());
    app["standard_jobs"]
        .as_object_mut()
        .unwrap()
        .remove("test_host_needs");
    let answer = expanded(&fixture["root"], path, app).unwrap();
    for job in answer["jobs"].as_array().unwrap() {
        if job["kind"] == "tests" {
            assert!(job.get("host_needs").is_none());
        }
    }
}

#[test]
fn a_document_without_standard_jobs_is_read_as_it_is() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let plain = serde_json::json!({"jobs": [{"id": "tests-app-demo", "kind": "tests"}]});
    assert_eq!(
        expanded(
            &fixture["root"],
            "apps/demo/TestJobDefinitions.json",
            plain.clone()
        )
        .unwrap(),
        plain
    );
}

#[test]
fn a_declaration_without_a_template_or_with_a_broken_part_is_refused() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let path = fixture["path"].as_str().unwrap();
    let error = expanded(&serde_json::json!({}), path, fixture["app"].clone()).unwrap_err();
    assert!(
        format!("{error:#}").contains("app_job_template"),
        "{error:#}"
    );
    let mut broken = fixture["app"].clone();
    broken["standard_jobs"]["tests"] = serde_json::json!({"": "not a list"});
    let error = expanded(&fixture["root"], path, broken).unwrap_err();
    assert!(format!("{error:#}").contains("'tests'"), "{error:#}");
}

#[test]
fn a_unit_goal_left_wholly_to_shared_crates_own_builds_is_refused() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let path = fixture["path"].as_str().unwrap();
    let mut shared_only = fixture["app"].clone();
    shared_only["standard_jobs"]["unit"] = serde_json::json!(["-p alpha", "-p gamma"]);
    let error = expanded(&fixture["root"], path, shared_only).unwrap_err();
    assert!(
        format!("{error:#}").contains("no invocation the app's own test build compiles"),
        "{error:#}"
    );
}
