//! Durable acceptance and VM-lab receipt value types.

use seeddesk_core::desktop_protocol::MAX_GENERATION_ARTIFACT_BYTES;
use seeddesk_core::repository_apps::{valid_repository_app_id, GateScope, GateSelection};

pub const APP_ARTIFACT_WARNING_BYTES: u64 = 64 * 1024 * 1024;

fn app_artifact_size_label(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    if bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}

pub fn app_artifact_hard_limit_label() -> String {
    app_artifact_size_label(MAX_GENERATION_ARTIFACT_BYTES)
}

/// A repository app whose exact accepted executable is valid but large
/// enough to deserve attention before it reaches the hard artifact limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppArtifactSizeAdvisory {
    pub application_id: String,
    pub bytes: u64,
}

impl AppArtifactSizeAdvisory {
    pub fn new(application_id: impl Into<String>, bytes: u64) -> Option<Self> {
        let application_id = application_id.into();
        (valid_repository_app_id(&application_id)
            && bytes > APP_ARTIFACT_WARNING_BYTES
            && bytes <= MAX_GENERATION_ARTIFACT_BYTES)
            .then_some(Self {
                application_id,
                bytes,
            })
    }

    pub fn size_label(&self) -> String {
        app_artifact_size_label(self.bytes)
    }
}

pub fn app_size_advisory_details(advisories: &[AppArtifactSizeAdvisory]) -> String {
    let count = advisories.len();
    let warning_level = app_artifact_size_label(APP_ARTIFACT_WARNING_BYTES);
    let hard_limit = app_artifact_hard_limit_label();
    let mut detail = if count == 1 {
        format!("1 app is above the {warning_level} warning level.")
    } else {
        format!("{count} apps are above the {warning_level} warning level.")
    };
    for advisory in advisories {
        detail.push_str(&format!(
            "\n{} is {} of the {hard_limit} per-app limit.",
            advisory.application_id,
            advisory.size_label()
        ));
    }
    detail.push_str(
        "\nThe candidate is valid. Consider trimming these payloads before they reach the limit.",
    );
    detail
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildReceipt {
    pub head_oid: String,
    /// Compatibility is distinct from source, output and acceptance identity.
    pub contract_key: Option<seeddesk_core::desktop_contract::ContractKey>,
    /// The revision embedded in retained runtime artifacts. It normally
    /// equals `head_oid`; a Markdown-only acceptance may reuse the canonical
    /// runtime without claiming those unchanged bytes were rebuilt.
    pub runtime_head_oid: String,
    /// What the accepted gate left behind: nothing for documentation, a
    /// registry preview's applications, or one complete generation — or, in
    /// a receipt an older gate wrote, the route it took.
    pub selection: GateSelection,
    /// Large repository-app payloads in this exact accepted revision. This is
    /// advice, not acceptance authority: every entry is below the hard limit.
    pub app_size_advisories: Vec<AppArtifactSizeAdvisory>,
    /// The commit of every asset repository worktree the chat had open, by
    /// repository, sorted by name: with `head_oid`, the exact set of commits
    /// this acceptance is for, and the set its offers are bound to.
    pub repositories: Vec<(String, String)>,
    /// True when preview payloads were not built because no pending job needed them: Try and guest
    /// boot wait for Build preview to freeze them, whereas Merge untested reads the receipt alone.
    pub runtime_deferred: bool,
}

impl BuildReceipt {
    pub fn gated(head_oid: impl Into<String>, scope: GateScope) -> Self {
        let head_oid = head_oid.into();
        Self {
            runtime_head_oid: head_oid.clone(),
            head_oid,
            selection: GateSelection::Gate(scope),
            app_size_advisories: Vec::new(),
            repositories: Vec::new(),
            runtime_deferred: false,
            contract_key: None,
        }
    }

    pub fn with_contract_key(
        mut self,
        key: Option<seeddesk_core::desktop_contract::ContractKey>,
    ) -> Self {
        self.contract_key = key;
        self
    }

    pub fn with_runtime_deferred(mut self) -> Self {
        self.runtime_deferred = true;
        self
    }

    pub fn awaits_runtime(&self) -> bool {
        self.runtime_deferred && self.gate_scope().is_some()
    }

    pub fn with_app_size_advisories(
        mut self,
        mut advisories: Vec<AppArtifactSizeAdvisory>,
    ) -> Self {
        advisories.sort_by(|left, right| left.application_id.cmp(&right.application_id));
        advisories.dedup_by(|left, right| left.application_id == right.application_id);
        self.app_size_advisories = advisories;
        self
    }

    pub fn documentation(head_oid: impl Into<String>, runtime_head_oid: impl Into<String>) -> Self {
        Self {
            head_oid: head_oid.into(),
            runtime_head_oid: runtime_head_oid.into(),
            selection: GateSelection::NoGate,
            app_size_advisories: Vec::new(),
            repositories: Vec::new(),
            runtime_deferred: false,
            contract_key: None,
        }
    }

    pub fn with_repositories(mut self, mut repositories: Vec<(String, String)>) -> Self {
        repositories.sort();
        repositories.dedup_by(|left, right| left.0 == right.0);
        self.repositories = repositories;
        self
    }

    pub fn gate_scope(&self) -> Option<&GateScope> {
        self.selection.gate_scope()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmLabReceipt {
    pub head_oid: String,
    /// Always false for this receipt grammar. Keeping it explicit in status
    /// makes a lab boot's standing unambiguous to both people and agents.
    pub accepted: bool,
}
