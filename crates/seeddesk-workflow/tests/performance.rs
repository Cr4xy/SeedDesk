//! The stable-boundary walk under synthetic load. Run with
//! scripts/performance.py. These tests are deliberately ignored by every
//! ordinary acceptance command.

use seeddesk_performance_support as support;
use std::hint::black_box;
use support::{measure, scale};

/// An app-only range over the real committed source tree. The synthetic app
/// is never read by a standing binary; object identities alone carry its edit.
struct AppOnlyTree<'a> {
    source: &'a seeddesk_workflow::preview_closure::GitRevisionTree,
    entries: std::collections::BTreeMap<String, String>,
}

impl seeddesk_workflow::preview_closure::RevisionTree for AppOnlyTree<'_> {
    fn entries(&self) -> &std::collections::BTreeMap<String, String> {
        &self.entries
    }

    fn read(&self, path: &str) -> anyhow::Result<Vec<u8>> {
        seeddesk_workflow::preview_closure::RevisionTree::read(self.source, path)
    }
}

#[test]
#[ignore = "opt-in performance workload"]
fn app_only_cold_classification_walk() {
    use seeddesk_workflow::preview_closure::{
        root_closure_changes, standing_closure_changes, GitRevisionTree, RevisionTree,
    };
    let root = &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success());
    let head = String::from_utf8(output.stdout).unwrap();
    let common_output = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(common_output.status.success());
    let common = String::from_utf8(common_output.stdout).unwrap();
    let source = GitRevisionTree::at(std::path::Path::new(common.trim()), head.trim()).unwrap();
    let mut before = source.entries().clone();
    let mut after = before.clone();
    for index in 0..scale() {
        let path = format!("apps/fixture-pencils/src/pencil{index}.rs");
        before.insert(path.clone(), "before".to_owned());
        after.insert(path, "after".to_owned());
    }
    let base = AppOnlyTree {
        source: &source,
        entries: before,
    };
    let candidate = AppOnlyTree {
        source: &source,
        entries: after,
    };
    // Deliberately force the walks that broad admission of app paths would
    // request on a cache miss. No answer cache or prefetched source hides it.
    measure(
        || {
            assert!(standing_closure_changes(black_box(&base), &candidate)
                .unwrap()
                .is_empty());
            assert!(root_closure_changes(black_box(&base), &candidate)
                .unwrap()
                .is_empty());
            scale() as u64
        },
        scale(),
    );
}
