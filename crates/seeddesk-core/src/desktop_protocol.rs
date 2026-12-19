//! Stable serialized contract shared by the broker, controller, and desktop
//! generation.
//!
//! The facade deliberately keeps the protocol's public API flat. Domain
//! modules own their definitions and validation, while callers continue to
//! import values from `seeddesk_core::desktop_protocol` without knowing the file
//! layout behind the contract.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    application_crash::{ApplicationExitOutcome, ApplicationProcessRole},
    model::{Point, Rect},
    performance::{GenerationSample, MAX_GENERATION_SAMPLES},
    session_control::SESSION_MANAGER_INHIBIT_FLAGS,
    widget_inspection::{
        WidgetInspection, WidgetInventoryPayload, WidgetInventoryProviderReply,
        WidgetInventoryWindowReply, WidgetSelection,
    },
};

mod actions;
mod applications;
mod capture;
mod catalog;
mod changes;
mod clipboard;
mod desktop_tools;
mod display;
mod events;
mod executables;
mod input_routing;
mod invisible_text;
mod key_descriptions;
mod keyboard_delivery;
mod manifest;
mod migration;
mod pointer_assist;
mod pointer_devices;
mod policy;
mod power;
mod scene;
mod sensors;
mod services;
mod session;
mod state;
mod tablet;
mod text_input;
mod transfer_mediation;
mod window;
mod wire;

pub use actions::*;
pub use applications::*;
pub use capture::*;
pub use catalog::*;
pub use changes::*;
pub use clipboard::*;
pub use desktop_tools::*;
pub use display::*;
pub use events::*;
pub use executables::*;
pub use input_routing::*;
pub use key_descriptions::*;
pub use keyboard_delivery::*;
pub use manifest::*;
pub use migration::*;
pub use pointer_assist::*;
pub use pointer_devices::*;
pub use policy::*;
pub use power::*;
pub use scene::*;
pub use sensors::*;
pub use services::*;
pub use session::*;
pub use state::*;
pub use tablet::*;
pub use text_input::*;
pub use transfer_mediation::*;
pub use window::*;
pub use wire::*;

pub use crate::resource_control::{BackgroundWorkUnavailable, MAX_BACKGROUND_WORK_REASON_CHARS};
pub use crate::session_control::{EndSessionPhase, ParticipantState};

/// Source normalization algorithm accepted by trusted revision inspection.
pub const DESKTOP_CONTRACT_ALGORITHM: u32 = 6;

/// Raised whenever the broker/generation request, response, manifest, or
/// action wire changes.
pub const DESKTOP_API_VERSION: u32 = 188;

/// Env var naming an eventfd the generation rings when its own threads finish work outside a
/// request; the broker answers with a wake-up event (without it, the generation uses timer
/// wake-ups).
pub const DESKTOP_DOORBELL_FD_ENV: &str = "SEEDDESK_DESKTOP_DOORBELL_FD";
/// Raised whenever the serialized state shape changes.
pub const DESKTOP_STATE_SCHEMA: u32 = 127;

/// Shared repair guidance for either side refusing the compatibility handshake.
pub const DESKTOP_PROTOCOL_RESTART_REQUIRED: &str =
    "This desktop version cannot run with the current SeedDesk session. \
     Update this chat from the current project and rebuild. If it is already \
     current, use Restart SeedDesk in the Mutator title bar.";
