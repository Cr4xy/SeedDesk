//! The "Access to SeedDesk's files" page: kept Always allow answers for
//! sandboxed repository apps and Flatpaks, each with Forget.

mod locale;
mod model;
mod service;
#[cfg(test)]
mod tests;
mod view;

pub(crate) use view::OwnFiles;
