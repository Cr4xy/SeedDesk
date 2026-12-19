//! What SeedTerm keeps with a window the person saves to start again at every
//! session start ([`seeddesk_app_window::shell::startup_state`]): where each of
//! its tabs was working, and which tab was in front.
//!
//! Only that. Scrollback, commands, what was typed and the environment are
//! the person's session and stay in it; a window started again opens fresh
//! shells in the same places. The data is small JSON the desktop keeps
//! without reading:
//!
//! ```json
//! {"v": 1, "tabs": [{"directory": "/home/person/project"}, {}], "front": 0}
//! ```
//!
//! A tab whose directory was not known, or cannot be written as text, is an
//! empty object, so the tabs and the one in front still line up. Data an
//! older SeedTerm kept may come back: anything not understood here is
//! ignored, and a value with no usable tabs changes nothing.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use seeddesk_app_window::shell::startup_state::MAX_STATE_BYTES;
use seeddesk_app_window::shell::WindowId;
use serde_json::{json, Value};

pub const VERSION: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub tabs: Vec<Option<PathBuf>>,
    pub front: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opening {
    pub directory: Option<PathBuf>,
    pub front: bool,
}

/// Tracks pending tabs for a restored window; tabs open a few at a time as
/// `crate::startup::Pool::admits` allows.
pub struct Restoring {
    pub window: WindowId,
    pub waiting: VecDeque<Opening>,
    pub front: Option<u64>,
}

/// Encodes window tabs and front index; if over the window state limit, drops trailing tab
/// directories until it fits so the tab list and front index are preserved.
#[must_use]
pub fn encode(tabs: &[Option<PathBuf>], front: usize) -> Value {
    let mut tabs: Vec<Value> = tabs
        .iter()
        .map(|directory| {
            match directory
                .as_deref()
                .filter(|directory| directory.is_absolute())
                .and_then(Path::to_str)
            {
                Some(directory) => json!({ "directory": directory }),
                None => json!({}),
            }
        })
        .collect();
    loop {
        let front = front.min(tabs.len().saturating_sub(1));
        let state = json!({ "v": VERSION, "tabs": Value::Array(tabs.clone()), "front": front });
        if serde_json::to_vec(&state).is_ok_and(|encoded| encoded.len() <= MAX_STATE_BYTES) {
            return state;
        }
        match tabs.iter().rposition(|tab| tab.get("directory").is_some()) {
            Some(last) => tabs[last] = json!({}),
            None => {
                tabs.pop();
            }
        }
    }
}

/// The tabs `state` names, or nothing when it is not data this SeedTerm
/// understands or names no tab. A directory that is not an absolute path is
/// read as one not known, and a front that names no tab as the first.
#[must_use]
pub fn decode(state: &Value) -> Option<Saved> {
    if state.get("v")?.as_u64()? != VERSION {
        return None;
    }
    let tabs: Vec<Option<PathBuf>> = state
        .get("tabs")?
        .as_array()?
        .iter()
        .filter(|tab| tab.is_object())
        .map(|tab| {
            tab.get("directory")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .filter(|directory| directory.is_absolute())
        })
        .collect();
    if tabs.is_empty() {
        return None;
    }
    let front = state
        .get("front")
        .and_then(Value::as_u64)
        .and_then(|front| usize::try_from(front).ok())
        .filter(|front| *front < tabs.len())
        .unwrap_or(0);
    Some(Saved { tabs, front })
}

impl Saved {
    /// Returns remaining tabs to open and whether tab 0 should be focused. If `first_stands` is
    /// false (a shell already running is never moved), tab 0 stays untouched and the first saved
    /// tab opens beside it.
    #[must_use]
    pub fn openings(self, first_stands: bool) -> (VecDeque<Opening>, bool) {
        let front = self.front;
        let mut openings: VecDeque<Opening> = self
            .tabs
            .into_iter()
            .enumerate()
            .map(|(index, directory)| Opening {
                directory,
                front: index == front,
            })
            .collect();
        let first_is_front = first_stands && openings.pop_front().is_some_and(|first| first.front);
        (openings, first_is_front)
    }
}

#[cfg(test)]
#[path = "startup_state_tests.rs"]
mod tests;
