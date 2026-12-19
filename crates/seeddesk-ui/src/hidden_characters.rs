//! The rule by which text from elsewhere is shown on one line, under the path
//! the toolkit's users have always named it by.
//!
//! The rule lives in `seeddesk-ui-contract`, so the device services can use it
//! without the toolkit. It is reexported by a module of its own rather than
//! from the crate root's reexport: the broker is built on this crate, and the
//! preview walk counts every module the root's reexport names as broker code.
//! There, every later change to the rule would lose Try and need Restart
//! SeedDesk, although the broker never calls it.
pub use seeddesk_ui_contract::hidden_characters::*;
