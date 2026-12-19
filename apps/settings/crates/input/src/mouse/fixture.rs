//! Tests run inside a live SeedDesk session, so `service` refuses real desktop IPC and tests use
//! this stateful fixture instead. It enforces serial checks, capability resolution, and full-list
//! replies because the window relies on all four.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use seeddesk_app_drawing::text::Text;

use crate::mouse::app::App;
use crate::mouse::service::{self, Acceleration, Device, Inventory, Kind, Settings};

#[must_use]
pub fn text() -> Text {
    Text::new().expect("the app's own font")
}

#[must_use]
pub fn mouse_defaults() -> Settings {
    Settings {
        enabled: None,
        wheel_scroll_factor: Some(1.0),
        speed: Some(0.0),
        acceleration: Some(Acceleration::Flat),
        left_handed: Some(false),
        natural_scroll: Some(false),
        tap: None,
        disable_while_typing: None,
    }
}

#[must_use]
pub fn touchpad_defaults() -> Settings {
    Settings {
        enabled: Some(true),
        tap: Some(false),
        disable_while_typing: Some(true),
        ..mouse_defaults()
    }
}

fn device(identity: u64, name: &str, kind: Kind, defaults: Settings) -> Device {
    Device {
        device: identity,
        name: name.to_owned(),
        kind,
        motion_observed: Some(true),
        association: format!("Device serial: {identity:04}. Preferences follow this device."),
        current: defaults.clone(),
        defaults,
        configured: Settings::default(),
        problem: None,
        forgettable: false,
    }
}

#[must_use]
pub fn two_devices() -> Inventory {
    Inventory {
        serial: 3,
        devices: vec![
            device(1, "Fixture Mouse", Kind::Mouse, mouse_defaults()),
            device(2, "Fixture Touchpad", Kind::Touchpad, touchpad_defaults()),
        ],
        truncated: false,
        notice: None,
        unsaved: false,
        choices: 0,
        epoch: 0,
        history: false,
    }
}

#[must_use]
pub fn many_devices(count: u64) -> Inventory {
    Inventory {
        serial: 3,
        devices: (1..=count)
            .map(|identity| {
                device(
                    identity,
                    &format!("Fixture Mouse {identity}"),
                    Kind::Mouse,
                    mouse_defaults(),
                )
            })
            .collect(),
        truncated: false,
        notice: None,
        unsaved: false,
        choices: 0,
        epoch: 0,
        history: false,
    }
}

/// Unset fields fall back to `defaults`, and unsupported settings return an error atomically rather
/// than being partially applied.
fn resolve(chosen: &Settings, defaults: &Settings) -> Result<Settings, String> {
    if chosen
        .wheel_scroll_factor
        .is_some_and(|factor| !factor.is_finite() || factor <= 0.0)
    {
        return Err("Wheel scroll amount must be a finite number greater than zero.".into());
    }
    if (chosen.enabled.is_some() && defaults.enabled.is_none())
        || (chosen.wheel_scroll_factor.is_some() && defaults.wheel_scroll_factor.is_none())
        || (chosen.speed.is_some() && defaults.speed.is_none())
        || (chosen.acceleration.is_some() && defaults.acceleration.is_none())
        || (chosen.left_handed.is_some() && defaults.left_handed.is_none())
        || (chosen.natural_scroll.is_some() && defaults.natural_scroll.is_none())
        || (chosen.tap.is_some() && defaults.tap.is_none())
        || (chosen.disable_while_typing.is_some() && defaults.disable_while_typing.is_none())
    {
        return Err(
            "This device does not support one of those settings. Refresh the device list."
                .to_owned(),
        );
    }
    Ok(Settings {
        enabled: chosen.enabled.or(defaults.enabled),
        wheel_scroll_factor: chosen.wheel_scroll_factor.or(defaults.wheel_scroll_factor),
        speed: chosen.speed.or(defaults.speed),
        acceleration: chosen.acceleration.or(defaults.acceleration),
        left_handed: chosen.left_handed.or(defaults.left_handed),
        natural_scroll: chosen.natural_scroll.or(defaults.natural_scroll),
        tap: chosen.tap.or(defaults.tap),
        disable_while_typing: chosen
            .disable_while_typing
            .or(defaults.disable_while_typing),
    })
}

pub struct Desktop {
    requests: Rc<RefCell<Vec<serde_json::Value>>>,
    state: Rc<RefCell<Inventory>>,
    restless: Rc<Cell<bool>>,
    slow: Rc<Cell<Option<usize>>>,
    failed_saves: Rc<Cell<usize>>,
}

impl Desktop {
    #[must_use]
    pub fn take(&self) -> Vec<serde_json::Value> {
        std::mem::take(&mut *self.requests.borrow_mut())
    }

    pub fn forget(&self) {
        self.requests.borrow_mut().clear();
    }

    /// Bump device list `serial` to simulate hotplug or desktop reload invalidating pending
    /// changes.
    pub fn moved_on(&self) {
        self.state.borrow_mut().serial += 1;
    }

    /// Bump `serial` after every query so changes always fail the serial check.
    pub fn never_settles(&self) {
        self.restless.set(true);
    }

    /// Apply the next `count` choices but report completed save failures.
    pub fn fails_saving(&self, count: usize) {
        self.failed_saves.set(count);
    }

    /// Simulates slow disk saves: applies the change, stalls its reply and the next `questions`
    /// queries until save finishes, and rejects concurrent changes meanwhile.
    pub fn saves_slowly(&self, questions: usize) {
        self.slow.set(Some(questions));
    }
}

#[must_use]
pub fn recording(inventory: Inventory) -> Desktop {
    let requests = Rc::new(RefCell::new(Vec::new()));
    let state = Rc::new(RefCell::new(inventory));
    let restless = Rc::new(Cell::new(false));
    let slow = Rc::new(Cell::new(None));
    let failed_saves = Rc::new(Cell::new(0));
    let failures = Rc::clone(&failed_saves);
    let recorded = Rc::clone(&requests);
    let shared = Rc::clone(&state);
    let moving = Rc::clone(&restless);
    let armed = Rc::clone(&slow);
    let saving = Cell::new(None::<usize>);
    service::stand_a_desktop_up(move |body| {
        let request = serde_json::from_slice::<serde_json::Value>(body).expect("a JSON request");
        recorded.borrow_mut().push(request.clone());
        let mut inventory = shared.borrow_mut();
        let operation = request["operation"].as_str().unwrap_or_default();
        match saving.get() {
            Some(questions) if operation == "query" => {
                if questions > 0 {
                    saving.set(Some(questions - 1));
                    return Err(service::still_working_answer());
                }
                saving.set(None);
            }
            Some(_) => {
                return Ok(service::refusal_answer(
                    "Device settings are changing. Refresh the list and try again.",
                ));
            }
            None => {}
        }
        if operation == "query" {
            let answer = service::devices_answer(&inventory);
            if moving.get() {
                inventory.serial += 1;
            }
            return Ok(answer);
        }
        if operation == "forget_history" {
            for device in inventory
                .devices
                .iter_mut()
                .filter(|device| device.forgettable)
            {
                device.problem = None;
                device.forgettable = false;
            }
            inventory.history = false;
            inventory.serial += 1;
            return Ok(service::devices_answer(&inventory));
        }
        if request["serial"].as_u64() != Some(inventory.serial) {
            return Ok(service::refusal_answer(
                "The device list or settings changed. Refresh and try again.",
            ));
        }
        let identity = request["device"].as_u64().unwrap_or_default();
        let Some(device) = inventory
            .devices
            .iter_mut()
            .find(|device| device.device == identity)
        else {
            return Ok(service::refusal_answer(
                "The selected device disconnected. Refresh the device list.",
            ));
        };
        let chosen = if operation == "reset" {
            Settings::default()
        } else {
            serde_json::from_value::<Settings>(request["settings"].clone())
                .expect("settings the window sent")
        };
        match resolve(&chosen, &device.defaults) {
            Ok(current) => {
                device.current = current;
                device.configured = chosen;
                inventory.serial += 1;
                if failures.get() > 0 {
                    failures.set(failures.get() - 1);
                    inventory.unsaved = true;
                    inventory.notice =
                        Some("Device choices are applied but not confirmed saved.".into());
                    return Ok(service::refusal_answer(
                        "Applied for this session, but saving failed.",
                    ));
                }
                inventory.unsaved = false;
                inventory.notice = None;
                if let Some(questions) = armed.take() {
                    saving.set(Some(questions));
                    return Err(service::still_working_answer());
                }
                Ok(service::devices_answer(&inventory))
            }
            Err(reason) => Ok(service::refusal_answer(&reason)),
        }
    });
    Desktop {
        requests,
        state,
        restless,
        slow,
        failed_saves,
    }
}

#[must_use]
pub fn app(inventory: Inventory) -> App {
    let _desktop = recording(inventory);
    App::new(text())
}

#[must_use]
pub fn app_recording(_desktop: &Desktop) -> App {
    App::new(text())
}
