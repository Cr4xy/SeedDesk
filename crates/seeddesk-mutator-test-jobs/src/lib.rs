//! Test Jobs data model (`test_jobs`), Gate Runner Servers (`gate_runners`),
//! and the Test Jobs overview view (`view`).

pub mod gate_runners;
pub mod test_jobs;
pub mod view;

pub(crate) use seeddesk_mutator_locale::panels as panels_localization;
pub(crate) use seeddesk_mutator_paint::{
    cleanup, events, local_civil_time, paint::*, skins, skins::looks, theme::*,
};
pub(crate) use seeddesk_ui::appearance::skin::State;

// The release build refuses a production executable carrying this marker
// (`seeddesk_core::test_only_features`).
#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-mutator-test-jobs/test-support");
