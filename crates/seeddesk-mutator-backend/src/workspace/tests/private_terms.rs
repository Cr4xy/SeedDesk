//! The private-term facts every gate and diagnostic of a chat is handed
//! (`workspace/private_terms.rs`).

use super::lifecycle_tests::helpers::*;
use super::private_terms::{ENVIRONMENT, FILE, MOUNT};
use super::BuildSandboxResources;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

#[test]
fn every_gate_and_diagnostic_is_handed_the_facts_where_the_check_reads_them() {
    // Sealed, so the facts are read from the test's own emptied home, as the
    // Mutator reads the person's (`write_for_chat` reads none otherwise).
    seeddesk_test_seal::seal_test!();
    let (_temporary, _repository, workspace) = create_workspace(95);
    for resources in [
        BuildSandboxResources::AUTHORITATIVE_GATE,
        BuildSandboxResources::FLAKE_GATE,
        BuildSandboxResources::FOCUSED_COMMAND,
    ] {
        let command = build_helper_true_cmd(&workspace, 95, resources);
        let arguments = cmd_args(&command);
        let mount = arguments
            .iter()
            .position(|argument| argument == MOUNT)
            .unwrap_or_else(|| panic!("{resources:?} mounts no facts"));
        assert_eq!(arguments[mount - 2], "--ro-bind", "{resources:?}");
        let facts: Value =
            serde_json::from_slice(&fs::read(Path::new(&arguments[mount - 1]).join(FILE)).unwrap())
                .unwrap();
        assert_eq!(facts["schema"], json!(1), "{resources:?}");
        // The test's emptied home keeps no list: the check is off.
        assert_eq!(facts["list"], json!("absent"), "{resources:?}");
        assert_eq!(
            cmd_env(&command, ENVIRONMENT),
            Some(Path::new(MOUNT).join(FILE).into_os_string()),
            "{resources:?} names the facts in {ENVIRONMENT}"
        );
    }
}
