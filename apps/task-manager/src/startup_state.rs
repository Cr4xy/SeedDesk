//! What a Task Manager window keeps when the person saves it to start
//! automatically each time SeedDesk starts, and how it restores that choice.
//!
//! It keeps which page the window was showing (`processes`, `performance` or
//! `stalls`) and, while it was watching another machine, that machine's SSH
//! alias:
//!
//! ```json
//! {"v": 1, "tab": "performance", "machine": "builder"}
//! ```
//!
//! A saved machine the window has not turned to yet, because the machine list
//! is still being read, is kept all the same.
//!
//! When the window shows **This computer**, `"machine"` is omitted. Reading
//! the value back restores whatever is understood and still available: an
//! unknown version is ignored, an unknown tab or invalid machine name is
//! passed over without affecting the other field, and a machine that is no
//! longer in the person's machine list stays on **This computer**.

use seeddesk_app_window::shell::startup_state::MAX_STATE_BYTES;
use serde_json::{json, Value};

use crate::app::{App, Tab};
use crate::remote::valid_alias;

/// The version of the object this module writes, and the only one it reads.
const VERSION: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SavedMachine {
    /// **This computer** (`"machine"` omitted or `null`).
    ThisComputer,
    /// Another machine by its validated SSH alias.
    Remote(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Saved {
    pub tab: Option<Tab>,
    pub machine: Option<SavedMachine>,
}

#[must_use]
pub(crate) fn of(app: &App) -> Option<Value> {
    let mut state = json!({
        "v": VERSION,
        "tab": tab_name(app.tab),
    });
    if let Some(alias) = app.chosen_machine().filter(|alias| valid_alias(alias)) {
        state["machine"] = json!(alias);
    }
    serde_json::to_vec(&state)
        .is_ok_and(|encoded| encoded.len() <= MAX_STATE_BYTES)
        .then_some(state)
}

#[must_use]
pub(crate) fn decode(state: &Value) -> Option<Saved> {
    if state.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return None;
    }
    let tab = state.get("tab").and_then(Value::as_str).and_then(tab_named);
    let machine = match state.get("machine") {
        None | Some(Value::Null) => Some(SavedMachine::ThisComputer),
        Some(Value::String(alias)) if valid_alias(alias) => {
            Some(SavedMachine::Remote(alias.clone()))
        }
        Some(_) => None,
    };
    Some(Saved { tab, machine })
}

/// Stand `app` on the tab and machine `state` names, when still available.
/// Answers whether anything visible changed or a machine-list load was queued.
pub(crate) fn restore(app: &mut App, state: &Value) -> bool {
    let Some(saved) = decode(state) else {
        return false;
    };
    app.restore_startup(saved.tab, saved.machine)
}

const fn tab_name(tab: Tab) -> &'static str {
    match tab {
        Tab::Processes => "processes",
        Tab::Performance => "performance",
        Tab::Stalls => "stalls",
    }
}

fn tab_named(name: &str) -> Option<Tab> {
    Tab::ALL.into_iter().find(|tab| tab_name(*tab) == name)
}

#[cfg(test)]
#[path = "startup_state_tests.rs"]
mod tests;
