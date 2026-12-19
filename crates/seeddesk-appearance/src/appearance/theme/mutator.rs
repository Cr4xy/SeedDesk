//! Roles for `crates/seeddesk-mutator` via `ui/theme.rs` (same-named roles across modules are
//! distinct; Original matches pre-theme values). Text sizes and layout distances scale with the
//! user's text size at draw time; corners stay unscaled unless drawing code overrides.

use super::readability::{Distinct, Pair, PairGroup, Status};
use super::AccentRoles;
use serde::{Deserialize, Serialize};

pub mod button;
pub mod card;
pub mod dialogs;
pub mod field;
pub mod flake_hunt;
pub mod header;
pub mod manager;
pub mod menu;
pub mod models;
pub mod overlays;
pub mod plan;
pub mod questions;
pub mod review;
pub mod search;
pub mod settings;
pub mod sidebar;
pub mod status;
pub mod test_jobs;
pub mod transcript;
pub mod window;
pub mod wishlist;

/// A length in logical pixels that need not be whole, such as the corner of a
/// small mark or the radius of a dot. A theme file writes it as a plain number.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fraction(pub f32);

// A theme file cannot write a NaN, so every length one holds equals itself.
impl Eq for Fraction {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutatorPalette {
    pub window: window::WindowPalette,
    pub status: status::StatusPalette,
    pub models: models::ModelPalette,
    pub menu: menu::MenuPalette,
    pub card: card::CardPalette,
    pub field: field::FieldPalette,
    pub button: button::ButtonPalette,
    pub header: header::HeaderPalette,
    pub sidebar: sidebar::SidebarPalette,
    pub transcript: transcript::TranscriptPalette,
    pub review: review::ReviewPalette,
    pub settings: settings::SettingsPalette,
    pub dialogs: dialogs::DialogPalette,
    pub overlays: overlays::OverlayPalette,
    pub manager: manager::ManagerPalette,
    pub test_jobs: test_jobs::TestJobsPalette,
    pub wishlist: wishlist::WishlistPalette,
    pub flake_hunt: flake_hunt::FlakeHuntPalette,
    pub search: search::SearchPalette,
    pub plan: plan::PlanPalette,
    pub questions: questions::QuestionPalette,
}

impl MutatorPalette {
    pub const ORIGINAL: Self = Self {
        window: window::WindowPalette::ORIGINAL,
        status: status::StatusPalette::ORIGINAL,
        models: models::ModelPalette::ORIGINAL,
        menu: menu::MenuPalette::ORIGINAL,
        card: card::CardPalette::ORIGINAL,
        field: field::FieldPalette::ORIGINAL,
        button: button::ButtonPalette::ORIGINAL,
        header: header::HeaderPalette::ORIGINAL,
        sidebar: sidebar::SidebarPalette::ORIGINAL,
        transcript: transcript::TranscriptPalette::ORIGINAL,
        review: review::ReviewPalette::ORIGINAL,
        settings: settings::SettingsPalette::ORIGINAL,
        dialogs: dialogs::DialogPalette::ORIGINAL,
        overlays: overlays::OverlayPalette::ORIGINAL,
        manager: manager::ManagerPalette::ORIGINAL,
        test_jobs: test_jobs::TestJobsPalette::ORIGINAL,
        wishlist: wishlist::WishlistPalette::ORIGINAL,
        flake_hunt: flake_hunt::FlakeHuntPalette::ORIGINAL,
        search: search::SearchPalette::ORIGINAL,
        plan: plan::PlanPalette::ORIGINAL,
        questions: questions::QuestionPalette::ORIGINAL,
    };

    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.window.follow(accent);
        self.field.follow(accent);
        self.button.follow(accent);
        self.header.follow(accent);
        self.sidebar.follow(accent);
        self.transcript.follow(accent);
        self.settings.follow(accent);
        self.overlays.follow(accent);
        self.test_jobs.follow(accent);
        self.wishlist.follow(accent);
        self.flake_hunt.follow(accent);
        self.search.follow(accent);
        self.questions.follow(accent);
        self.plan.follow(accent);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutatorTypography {
    pub window: window::WindowTypography,
    pub menu: menu::MenuTypography,
    pub card: card::CardTypography,
    pub header: header::HeaderTypography,
    pub sidebar: sidebar::SidebarTypography,
    pub transcript: transcript::TranscriptTypography,
    pub review: review::ReviewTypography,
    pub settings: settings::SettingsTypography,
    pub dialogs: dialogs::DialogTypography,
    pub overlays: overlays::OverlayTypography,
    pub manager: manager::ManagerTypography,
    pub test_jobs: test_jobs::TestJobsTypography,
    pub wishlist: wishlist::WishlistTypography,
    pub flake_hunt: flake_hunt::FlakeHuntTypography,
    pub search: search::SearchTypography,
    pub plan: plan::PlanTypography,
    pub questions: questions::QuestionTypography,
}

impl MutatorTypography {
    pub const ORIGINAL: Self = Self {
        window: window::WindowTypography::ORIGINAL,
        menu: menu::MenuTypography::ORIGINAL,
        card: card::CardTypography::ORIGINAL,
        header: header::HeaderTypography::ORIGINAL,
        sidebar: sidebar::SidebarTypography::ORIGINAL,
        transcript: transcript::TranscriptTypography::ORIGINAL,
        review: review::ReviewTypography::ORIGINAL,
        settings: settings::SettingsTypography::ORIGINAL,
        dialogs: dialogs::DialogTypography::ORIGINAL,
        overlays: overlays::OverlayTypography::ORIGINAL,
        manager: manager::ManagerTypography::ORIGINAL,
        test_jobs: test_jobs::TestJobsTypography::ORIGINAL,
        wishlist: wishlist::WishlistTypography::ORIGINAL,
        flake_hunt: flake_hunt::FlakeHuntTypography::ORIGINAL,
        search: search::SearchTypography::ORIGINAL,
        plan: plan::PlanTypography::ORIGINAL,
        questions: questions::QuestionTypography::ORIGINAL,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutatorShape {
    pub window: window::WindowShape,
    pub menu: menu::MenuShape,
    pub card: card::CardShape,
    pub header: header::HeaderShape,
    pub sidebar: sidebar::SidebarShape,
    pub transcript: transcript::TranscriptShape,
    pub review: review::ReviewShape,
    pub settings: settings::SettingsShape,
    pub dialogs: dialogs::DialogShape,
    pub overlays: overlays::OverlayShape,
    pub manager: manager::ManagerShape,
    pub test_jobs: test_jobs::TestJobsShape,
    pub wishlist: wishlist::WishlistShape,
    pub flake_hunt: flake_hunt::FlakeHuntShape,
    pub search: search::SearchShape,
    pub plan: plan::PlanShape,
    pub questions: questions::QuestionShape,
}

impl MutatorShape {
    pub const ORIGINAL: Self = Self {
        window: window::WindowShape::ORIGINAL,
        menu: menu::MenuShape::ORIGINAL,
        card: card::CardShape::ORIGINAL,
        header: header::HeaderShape::ORIGINAL,
        sidebar: sidebar::SidebarShape::ORIGINAL,
        transcript: transcript::TranscriptShape::ORIGINAL,
        review: review::ReviewShape::ORIGINAL,
        settings: settings::SettingsShape::ORIGINAL,
        dialogs: dialogs::DialogShape::ORIGINAL,
        overlays: overlays::OverlayShape::ORIGINAL,
        manager: manager::ManagerShape::ORIGINAL,
        test_jobs: test_jobs::TestJobsShape::ORIGINAL,
        wishlist: wishlist::WishlistShape::ORIGINAL,
        flake_hunt: flake_hunt::FlakeHuntShape::ORIGINAL,
        search: search::SearchShape::ORIGINAL,
        plan: plan::PlanShape::ORIGINAL,
        questions: questions::QuestionShape::ORIGINAL,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutatorSpacing {
    pub window: window::WindowSpacing,
    pub menu: menu::MenuSpacing,
    pub header: header::HeaderSpacing,
    pub sidebar: sidebar::SidebarSpacing,
    pub transcript: transcript::TranscriptSpacing,
    pub review: review::ReviewSpacing,
    pub settings: settings::SettingsSpacing,
    pub dialogs: dialogs::DialogSpacing,
    pub overlays: overlays::OverlaySpacing,
    pub manager: manager::ManagerSpacing,
    pub test_jobs: test_jobs::TestJobsSpacing,
    pub wishlist: wishlist::WishlistSpacing,
    pub flake_hunt: flake_hunt::FlakeHuntSpacing,
    pub search: search::SearchSpacing,
    pub plan: plan::PlanSpacing,
    pub questions: questions::QuestionSpacing,
}

impl MutatorSpacing {
    pub const ORIGINAL: Self = Self {
        window: window::WindowSpacing::ORIGINAL,
        menu: menu::MenuSpacing::ORIGINAL,
        header: header::HeaderSpacing::ORIGINAL,
        sidebar: sidebar::SidebarSpacing::ORIGINAL,
        transcript: transcript::TranscriptSpacing::ORIGINAL,
        review: review::ReviewSpacing::ORIGINAL,
        settings: settings::SettingsSpacing::ORIGINAL,
        dialogs: dialogs::DialogSpacing::ORIGINAL,
        overlays: overlays::OverlaySpacing::ORIGINAL,
        manager: manager::ManagerSpacing::ORIGINAL,
        test_jobs: test_jobs::TestJobsSpacing::ORIGINAL,
        wishlist: wishlist::WishlistSpacing::ORIGINAL,
        flake_hunt: flake_hunt::FlakeHuntSpacing::ORIGINAL,
        search: search::SearchSpacing::ORIGINAL,
        plan: plan::PlanSpacing::ORIGINAL,
        questions: questions::QuestionSpacing::ORIGINAL,
    };
}

/// The shadows of the Mutator window. Original's Mutator casts none: the veils
/// it lays behind a card are colours of the palette ([`card`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutatorElevation {}

impl MutatorElevation {
    pub const ORIGINAL: Self = Self {};
}

/// The pairs of the Mutator's colours drawn one on the other, part by part,
/// which every shipped theme has to keep readable ([`super::readability`]).
pub(super) const PAIRS: &[&[Pair]] = &[
    button::PAIRS,
    card::PAIRS,
    dialogs::PAIRS,
    field::PAIRS,
    flake_hunt::PAIRS,
    header::PAIRS,
    manager::PAIRS,
    menu::PAIRS,
    overlays::PAIRS,
    plan::PAIRS,
    questions::PAIRS,
    review::PAIRS,
    search::PAIRS,
    settings::PAIRS,
    sidebar::PAIRS,
    status::PAIRS,
    test_jobs::PAIRS,
    transcript::PAIRS,
    window::PAIRS,
    wishlist::PAIRS,
];

pub(super) const PAIR_GROUPS: &[&[PairGroup]] = &[
    models::PAIR_GROUPS,
    overlays::PAIR_GROUPS,
    questions::PAIR_GROUPS,
    review::PAIR_GROUPS,
    sidebar::PAIR_GROUPS,
    test_jobs::PAIR_GROUPS,
    transcript::PAIR_GROUPS,
    window::PAIR_GROUPS,
];

/// Colours per part that distinguish items and must stay distinct from each other and from the
/// accent in every shipped theme.
pub(super) const DISTINCT: &[&[Distinct]] = &[
    models::DISTINCT,
    sidebar::DISTINCT,
    status::DISTINCT,
    test_jobs::DISTINCT,
];

pub(super) const STATUS: &[&[Status]] = &[
    button::STATUS,
    card::STATUS,
    dialogs::STATUS,
    field::STATUS,
    flake_hunt::STATUS,
    header::STATUS,
    manager::STATUS,
    menu::STATUS,
    models::STATUS,
    overlays::STATUS,
    plan::STATUS,
    questions::STATUS,
    review::STATUS,
    search::STATUS,
    settings::STATUS,
    sidebar::STATUS,
    status::STATUS,
    test_jobs::STATUS,
    transcript::STATUS,
    window::STATUS,
    wishlist::STATUS,
];
