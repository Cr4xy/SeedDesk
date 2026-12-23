//! Per-window startup state saved by SeedDesk when the person keeps a Stopwatch window in a
//! startup arrangement. Keeps only the active tab (`stopwatch` or `countdown`).

use seeddesk_app_window::shell::startup_state::MAX_STATE_BYTES;
use serde_json::{json, Value};

use crate::activation::{tab_of, SECTION_COUNTDOWN, SECTION_STOPWATCH};
use crate::app::{App, Tab};

const VERSION: u64 = 1;

#[must_use]
pub(crate) fn of(app: &App) -> Option<Value> {
    let state = json!({
        "v": VERSION,
        "tab": tab_name(app.tab),
    });
    serde_json::to_vec(&state)
        .is_ok_and(|encoded| encoded.len() <= MAX_STATE_BYTES)
        .then_some(state)
}

#[must_use]
pub(crate) fn decode(state: &Value) -> Option<Tab> {
    if state.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return None;
    }
    state.get("tab").and_then(Value::as_str).and_then(tab_of)
}

pub(crate) fn restore(app: &mut App, state: &Value) -> bool {
    let Some(tab) = decode(state) else {
        return false;
    };
    app.restore_startup_tab(tab)
}

const fn tab_name(tab: Tab) -> &'static str {
    match tab {
        Tab::Stopwatch => SECTION_STOPWATCH,
        Tab::Countdown => SECTION_COUNTDOWN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_both_tabs() {
        let mut app = crate::fixture::app("startup-state-roundtrip");
        assert_eq!(of(&app), Some(json!({"v": 1, "tab": "stopwatch"})));
        assert_eq!(decode(&of(&app).unwrap()), Some(Tab::Stopwatch));

        app.show(Tab::Countdown);
        assert_eq!(of(&app), Some(json!({"v": 1, "tab": "countdown"})));
        assert_eq!(decode(&of(&app).unwrap()), Some(Tab::Countdown));
    }

    #[test]
    fn ignores_unknown_versions_and_tabs() {
        for bad in [
            json!({"v": 2, "tab": "countdown"}),
            json!({"tab": "countdown"}),
            json!({"v": 1, "tab": "alarm"}),
            json!({"v": 1}),
            json!("countdown"),
        ] {
            assert_eq!(decode(&bad), None, "{bad}");
        }
    }
}
