//! A startup launch description shared by the generation and retained runner.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const ARGUMENT: &str = "--seeddesk-autostart-launch";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub command: Vec<String>,
    pub directory: Option<PathBuf>,
    pub dbus_name: Option<String>,
    pub report: PathBuf,
}
