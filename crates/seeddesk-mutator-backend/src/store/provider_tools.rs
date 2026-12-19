//! The provider catalog and durable notices a useful input still owes.
//! Routed information shares this store without creating an input of its own.

use super::{open_owned_sidecar, ChatStore};
use crate::{validate_chat_identity, CarriedNotice, ToolRoles};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderTools {
    pub roles: ToolRoles,
    /// Context keys in PickerGrid::offering order, as in the launch schema.
    pub models: Vec<String>,
    /// Only names, sorted; schema changes alone do not change this catalog.
    pub tools: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderToolNotice {
    pub notice: CarriedNotice,
    /// A mixed handover keeps its immutable command text. Its launch notices
    /// are added to the transport prompt until this outbox operation is spent.
    pub handover: Option<String>,
    /// The contiguous transcript boundary this handover's extra notice fed.
    pub handover_fed: Option<usize>,
    /// A durable, non-waking routed update, retained until a useful input takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<crate::question_routing::ParentMessage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderToolState {
    pub offered: ProviderTools,
    pub notices: Vec<ProviderToolNotice>,
}

impl ChatStore {
    pub fn read_provider_tools(&self, identity: &str) -> Result<Option<ProviderToolState>> {
        validate_chat_identity(identity)?;
        let path = self.directory.join(format!("{identity}.provider-tools-v1"));
        let Some((file, _)) = open_owned_sidecar(&path, "saved provider tools")? else {
            return Ok(None);
        };
        // A catalog and undelivered notices are content, not a fixed-size
        // identity sidecar. Use the same reader as the durable outbox.
        let bytes = crate::read_content_bytes(file).context("read saved provider tools")?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .context("decode saved provider tools")
    }

    pub fn write_provider_tools(&self, identity: &str, state: &ProviderToolState) -> Result<()> {
        validate_chat_identity(identity)?;
        self.replace_content_json(
            &self.directory.join(format!("{identity}.provider-tools-v1")),
            state,
        )?;
        self.ensure_sidecars_durable()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_chat_store;

    #[test]
    fn stored_provider_tools_and_draft_openings_ignore_removed_reporter_fields() {
        let (_temporary, store) = test_chat_store();
        let identity = "0123456789abcdef0123456789abcdef";
        seeddesk_atomic_file::write(
            store.directory.join(format!("{identity}.provider-tools-v1")),
            br#"{"offered":{"roles":{"coordinator":false,"child":false,"reporter":{"Group":"Lens"}},"models":[],"tools":["snapshot"]},"notices":[]}"#,
        )
        .unwrap();
        let state = store
            .read_provider_tools(identity)
            .unwrap()
            .expect("legacy provider tools must decode");
        assert_eq!(state.offered.roles, ToolRoles::default());
        assert_eq!(state.offered.tools, vec!["snapshot"]);

        let opening: crate::PendingSharedOpening = serde_json::from_str(
            r#"{"reporter_start":{"run":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","attempt":1},"prepared":["Hello"],"mixed":false,"sent":0,"starts":1}"#,
        )
        .expect("legacy draft opening with reporter_start must decode");
        assert_eq!(opening.prepared, vec!["Hello"]);
        assert_eq!(opening.starts, 1);
    }
}
