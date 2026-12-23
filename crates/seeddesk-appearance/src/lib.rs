//! Shared appearance contract, theme data, validation and painters.
#![forbid(unsafe_code)]

pub mod appearance;
pub use appearance::*;
use seeddesk_interaction::clock;
use seeddesk_text::text_layout;
pub mod theme_check;
pub mod theme_convert;
