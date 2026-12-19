//! Transport-independent accessibility serving and assistance contracts.
#![forbid(unsafe_code)]

pub mod accessibility;
pub use accessibility::*;
use seeddesk_interaction::clock;
use seeddesk_text::composition;
