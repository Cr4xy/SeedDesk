//! What a Notepad window keeps when the person saves it to start
//! automatically each time SeedDesk starts: the files its tabs show, in tab
//! order, which of them is in front and where each one's caret stood.
//!
//! Never any text. A tab that is not a file on disk, such as a note of
//! Notepad's own, is not kept, and neither are a file's unsaved edits: those
//! stay in Notepad's own store, which brings its tabs back at every start as
//! it always does. What is kept looks like this:
//!
//! ```json
//! {"v":1,"files":[{"path":"/home/someone/notes.txt","caret":120}],"front":0}
//! ```
//!
//! A path that is not UTF-8 is kept as the array of its bytes, exactly as
//! the store keeps a file tab's path, so every file name comes back as it
//! was. `front` is missing when the tab in front was not a file. Starting
//! again, the files that still exist open through the same path a dropped
//! file takes, and anything missing or not understood is passed over
//! without a word: the person did not ask for anything just then.

use std::path::{Path, PathBuf};

use seeddesk_app_storage::saved::unix_path;
use seeddesk_app_window::shell::startup_state::MAX_STATE_BYTES;
use serde::Serialize;
use serde_json::Value;

use crate::app::{App, ContentState};
use crate::store::Backing;

/// The version a later Notepad raises when it changes what a field means.
const VERSION: u64 = 1;

/// 3/4 of MAX_STATE_BYTES to leave headroom for future fields.
const BUDGET: usize = MAX_STATE_BYTES * 3 / 4;

#[derive(Serialize)]
struct KeptFile {
    #[serde(with = "unix_path")]
    path: PathBuf,
    caret: usize,
}

/// The carets of the files a saved window had open, until each file's tab
/// is ready to take its own.
#[derive(Default)]
pub struct Carets(Vec<(PathBuf, usize)>);

/// What to keep with the window `app` shows, or nothing when no tab is a
/// file on disk.
pub fn kept(app: &App) -> Option<Value> {
    let mut files = Vec::new();
    let mut front = None;
    for (index, tab) in app.tabs.iter().enumerate() {
        let Backing::File { path } = &tab.record.backing else {
            continue;
        };
        if !path.is_absolute() {
            continue;
        }
        if index == app.active {
            front = Some(files.len());
        }
        files.push(KeptFile {
            path: path.clone(),
            caret: tab.document.caret(),
        });
    }
    if files.is_empty() {
        return None;
    }
    // Measured file by file, so that a window of many tabs is not encoded
    // again for every file left out. The tab in front has its room first.
    let sizes: Vec<usize> = files
        .iter()
        .map(|file| serde_json::to_vec(file).map_or(usize::MAX, |encoded| encoded.len() + 1))
        .collect();
    let mut room = BUDGET.saturating_sub(
        serde_json::to_vec(&serde_json::json!({"v": VERSION, "files": [], "front": files.len()}))
            .map_or(BUDGET, |encoded| encoded.len()),
    );
    if let Some(front) = front {
        room = room.checked_sub(sizes[front])?;
    }
    let mut keep = vec![false; files.len()];
    if let Some(front) = front {
        keep[front] = true;
    }
    for (index, size) in sizes.iter().enumerate() {
        if Some(index) == front {
            continue;
        }
        if *size > room {
            break;
        }
        room -= size;
        keep[index] = true;
    }
    let front = front.map(|front| keep[..front].iter().filter(|kept| **kept).count());
    let files: Vec<KeptFile> = files
        .into_iter()
        .zip(keep)
        .filter_map(|(file, kept)| kept.then_some(file))
        .collect();
    let files = serde_json::to_value(files).ok()?;
    let mut state = serde_json::json!({"v": VERSION, "files": files});
    if let Some(front) = front {
        state["front"] = front.into();
    }
    // The sums above never fall short of the encoding; this only makes sure
    // nothing larger than the budget ever leaves, whatever changes around it.
    serde_json::to_vec(&state)
        .is_ok_and(|encoded| encoded.len() <= BUDGET)
        .then_some(state)
}

/// Open again the files `state` names that still exist, with the one that
/// was in front in front, and remember where their carets go.
pub fn restore(app: &mut App, state: &Value) {
    let Some(saved) = state.get("files").and_then(Value::as_array) else {
        return;
    };
    let front = state.get("front").and_then(Value::as_u64);
    let mut paths = Vec::new();
    let mut opened_front = None;
    let mut carets = Vec::new();
    for (index, file) in saved.iter().enumerate() {
        let Some(path) = file
            .get("path")
            .and_then(|path| unix_path::deserialize(path).ok())
        else {
            continue;
        };
        if !still_there(&path) {
            continue;
        }
        if u64::try_from(index).ok() == front {
            opened_front = Some(paths.len());
        }
        if let Some(caret) = file
            .get("caret")
            .and_then(Value::as_u64)
            .and_then(|caret| usize::try_from(caret).ok())
            .filter(|caret| *caret > 0)
        {
            carets.push((path.clone(), caret));
        }
        paths.push(path);
    }
    if paths.is_empty() {
        return;
    }
    app.startup_carets.0 = carets;
    app.open_paths_with_front(&paths, opened_front);
}

/// Checks whether path exists, except network paths or links that could reach one must not be
/// stat'd on the window thread;
/// they pass through to the worker reader, which reports missing files.
fn still_there(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    crate::remote::is_remote(path) || std::fs::metadata(path).is_ok_and(|found| found.is_file())
}

/// Applies remembered carets once each tab's text loads unless the user moved it, and drops
/// missing-file carets once no reads remain pending.
/// Returns whether the active tab's caret moved (so the window scrolls to it).
pub fn place_carets(app: &mut App) -> bool {
    if app.startup_carets.0.is_empty() {
        return false;
    }
    let opening = app.opening();
    let mut front_moved = false;
    let mut waiting = std::mem::take(&mut app.startup_carets.0);
    waiting.retain(|(path, caret)| {
        let Some(index) = app.tabs.iter().position(
            |tab| matches!(&tab.record.backing, Backing::File { path: open } if open == path),
        ) else {
            return opening;
        };
        let tab = &mut app.tabs[index];
        match tab.content_state {
            ContentState::Loading => return true,
            ContentState::Ready => {}
            ContentState::Unreadable(_) | ContentState::Damaged => return false,
        }
        let document = &mut tab.document;
        // A file just opened has its caret at the start; one anywhere else
        // was put there by the person, who keeps it.
        if document.caret() == 0 && document.selection().is_none() && document.cursor_count() == 1 {
            document.place_caret(*caret, false);
            front_moved |= index == app.active;
            app.redraw = true;
        }
        false
    });
    app.startup_carets.0 = waiting;
    front_moved
}

#[cfg(test)]
#[path = "startup_state_tests.rs"]
mod tests;
