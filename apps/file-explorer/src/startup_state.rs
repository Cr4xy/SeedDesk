//! What a File Explorer window keeps when the person saves it to start again
//! at every session start, and how it stands there again.
//!
//! It keeps the folder each tab shows, which tab is in front and how the
//! files are shown, as a small versioned object:
//!
//! ```json
//! {"v": 1, "tabs": [{"folder": "/home/me"}, {"folder": "trash:"}], "front": 0, "view": "list"}
//! ```
//!
//! Which tabs can be kept at all is the browser's to say
//! ([`App::lasting_tabs`]): local folders and the Trash, never a network
//! location. A folder whose path is not UTF-8 is kept losslessly as the
//! array of its bytes, `{"folder": [47, 116, 109, 112, 47, 233]}`, as every
//! app keeps such a path ([`unix_path`]). When everything would not fit
//! in what the desktop keeps for one window, the tabs furthest from the one
//! in front are left out first.
//!
//! Reading it back takes what it understands and passes over the rest: a tab
//! it cannot read is skipped, the front tab and the view fall back to the
//! first tab and the view the window has, and a different version is not
//! read at all. Standing the tabs again is the browser's
//! ([`App::restore_tabs`]), which also skips folders that are gone.

use seeddesk_app_file_browser::app::App;
use seeddesk_app_file_browser::saved::unix_path;
use seeddesk_app_file_browser::shell::startup_state::MAX_STATE_BYTES;
use seeddesk_app_file_browser::views::View;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

const VERSION: u64 = 1;

#[derive(Serialize, Deserialize)]
struct KeptTab {
    #[serde(with = "unix_path")]
    folder: PathBuf,
}

/// What `app`'s window keeps, or nothing when no tab can be kept or even the
/// tab in front alone does not fit.
pub(crate) fn of(app: &App) -> Option<Value> {
    let (folders, mut front) = app.lasting_tabs()?;
    let mut tabs = folders
        .into_iter()
        .filter_map(|folder| serde_json::to_value(KeptTab { folder }).ok())
        .collect::<Vec<_>>();
    loop {
        let state = json!({
            "v": VERSION,
            "tabs": tabs,
            "front": front,
            "view": view_name(app.view),
        });
        if serde_json::to_vec(&state).is_ok_and(|encoded| encoded.len() <= MAX_STATE_BYTES) {
            return Some(state);
        }
        if tabs.len() <= 1 {
            return None;
        }
        if front + 1 < tabs.len() {
            tabs.pop();
        } else {
            tabs.remove(0);
            front -= 1;
        }
    }
}

pub(crate) fn restore(app: &mut App, state: &Value) -> bool {
    if state.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return false;
    }
    let mut changed = false;
    if let Some(view) = state
        .get("view")
        .and_then(Value::as_str)
        .and_then(view_named)
    {
        // Set quietly: nobody chose it just now, so nothing is said about it.
        changed |= app.view != view;
        app.view = view;
    }
    let front = state
        .get("front")
        .and_then(Value::as_u64)
        .and_then(|front| usize::try_from(front).ok())
        .unwrap_or(0);
    let Some(tabs) = state.get("tabs").and_then(Value::as_array) else {
        return changed;
    };
    // A tab that cannot be read is passed over like a folder that is gone:
    // the front tab counts only the ones read before it.
    let mut folders = Vec::new();
    let mut read_front = 0;
    for (index, tab) in tabs.iter().enumerate() {
        if let Ok(KeptTab { folder }) = KeptTab::deserialize(tab) {
            if index < front {
                read_front += 1;
            }
            folders.push(folder);
        }
    }
    let read_front = read_front.min(folders.len().saturating_sub(1));
    app.restore_tabs(&folders, read_front) || changed
}

const fn view_name(view: View) -> &'static str {
    match view {
        View::List => "list",
        View::Preview => "preview",
        View::Grid => "grid",
    }
}

fn view_named(name: &str) -> Option<View> {
    View::ALL.into_iter().find(|view| view_name(*view) == name)
}

#[cfg(test)]
#[path = "startup_state_tests.rs"]
mod tests;
