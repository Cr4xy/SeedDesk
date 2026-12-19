//! Test window and mock desktop helpers. Tests run inside a live SeedDesk session, so
//! `crate::keyboard::service` refuses real desktop IPC and tests must stand up a mock responder
//! here.

use seeddesk_app_drawing::text::Text;
use xkbcommon::xkb;

use crate::keyboard::app::{App, InUse};
use crate::keyboard::service::{self, Settings};

/// The keyboard the desktop this repository ships declares for itself.
pub const DEFAULT_LAYOUT: &str = "de";

pub fn app_with(layout: &str, variant: &str, options: &str) -> App {
    let settings = Settings {
        layout: layout.to_owned(),
        variant: variant.to_owned(),
        options: options.to_owned(),
        chosen: layout != DEFAULT_LAYOUT,
        default_layout: DEFAULT_LAYOUT.to_owned(),
        default_variant: String::new(),
        default_options: String::new(),
        input_method: None,
        input_method_active: false,
    };
    stand_a_desktop_up(settings);
    App::new(Text::new().expect("the app's own font"))
}

pub fn app() -> App {
    app_with(DEFAULT_LAYOUT, "", "")
}

/// Creates a Keyboard shortcuts tab `App` without standing up a mock desktop or sending initial
/// requests.
pub fn shortcut_app(view: crate::keyboard::app::View) -> App {
    App::for_view(Text::new().expect("the app's own font"), view)
}

/// Stateful mock desktop that persists accepted layout changes and rejects stale-base changes as
/// overtaken by another window.
/// Requests are not recorded; tests needing to inspect payloads must use
/// `service::stand_a_desktop_up` directly.
pub fn stand_a_desktop_up(settings: Settings) {
    let current = std::cell::RefCell::new(settings);
    let layout_mode = std::cell::Cell::new(super::layout_memory::Mode::Global);
    service::stand_a_desktop_up(move |body| {
        let request = serde_json::from_slice::<serde_json::Value>(body).expect("a JSON request");
        let operation = request["operation"].as_str().unwrap_or_default();
        if matches!(operation, "query_layout_memory" | "set_layout_memory") {
            if operation == "set_layout_memory" {
                layout_mode.set(serde_json::from_value(request["mode"].clone()).unwrap());
            }
            return Ok(serde_json::to_vec(&serde_json::json!({
                "result":"layout_memory", "version":1, "mode":layout_mode.get(),
                "status": if layout_mode.get() == super::layout_memory::Mode::Global { "global" } else { "ready" },
            })).unwrap());
        }
        let mut current = current.borrow_mut();
        match operation {
            "set_if_current" => {
                let expected = serde_json::to_value(current.declaration()).unwrap();
                if request["expected"] != expected {
                    return Ok(service::changed_elsewhere_answer(&current));
                }
                let field = |name: &str| request[name].as_str().unwrap_or_default().to_owned();
                current.layout = field("layout");
                current.variant = field("variant");
                current.options = field("options");
                current.chosen = true;
            }
            "reset" => {
                current.layout = current.default_layout.clone();
                current.variant = current.default_variant.clone();
                current.options = current.default_options.clone();
                current.chosen = false;
            }
            "set_input_method" => {
                let engine = request["engine"].as_str().map(str::to_owned);
                current.input_method_active = engine.is_some();
                current.input_method = engine;
            }
            _ => {}
        }
        Ok(service::keyboard_answer(&current))
    });
}

pub fn stand_a_refusing_desktop_up(reason: &'static str) {
    service::stand_a_desktop_up(move |_| Ok(service::refusal_answer(reason)));
}

pub fn in_use(app: &App, layouts: &str, variants: &str) -> Vec<InUse> {
    app.layouts_of(layouts, variants)
}

#[track_caller]
pub fn keymap_full(layouts: &str, variant: &str, options: &str) -> String {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_names(
        &context,
        "evdev",
        "pc105",
        layouts,
        variant,
        Some(options.to_owned()),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("this machine has the layouts the test names")
    .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
}

#[track_caller]
pub fn keymap(layouts: &str) -> String {
    keymap_full(layouts, "", "")
}
