//! The windows the tests are driven against.
//!
//! Every one of them is built out of a `GetManagedObjects` reply exactly as
//! shaped as the one BlueZ really sends, so the state under test came through
//! the same reader the running app uses rather than being assembled by hand
//! past it.

#[allow(unused_imports)]
use crate::pages::bluetooth::model::{
    DevicePresentation as _, KindPresentation as _, SnapshotPresentation as _,
    StatePresentation as _,
};
use seeddesk_app_drawing::text::Text;

use crate::pages::bluetooth::app::{App, Target};
use crate::pages::bluetooth::bluez::{self, link::Update};
use crate::pages::bluetooth::layout;

pub const HEADSET: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66";
pub const MOUSE: &str = "/org/bluez/hci0/dev_77_88_99_AA_BB_CC";
pub const UNNAMED: &str = "/org/bluez/hci0/dev_DD_EE_FF_00_11_22";

/// The one copy of DejaVu Sans every SeedDesk window is lettered with.
#[must_use]
pub fn text() -> Text {
    Text::new().expect("the shared font")
}

/// A window onto a machine with one radio, one connected headset, one
/// remembered mouse, and one device that has never said what it is called.
#[must_use]
pub fn app() -> App {
    let mut app = App::new(text());
    app.update(Update::Seen(Box::new(bluez::snapshot(
        &seeddesk_app_bluetooth::test_support::ordinary_reply(),
    ))));
    // This fixture represents a search started by this window. A raw BlueZ
    // Discovering property, by itself, never establishes that ownership.
    app.update(Update::Discovery {
        owner: String::new(),
        bus_id: None,
        adapters: vec!["/org/bluez/hci0".into()],
    });
    app
}

pub fn add_second_adapter(app: &mut App, name: &str) {
    app.snapshot
        .adapters
        .push(crate::pages::bluetooth::model::Adapter {
            path: "/org/bluez/hci1".to_owned(),
            name: name.to_owned(),
            ..crate::pages::bluetooth::model::Adapter::default()
        });
}

pub fn observe(app: &mut App, snapshot: crate::pages::bluetooth::model::Snapshot) -> bool {
    app.update(Update::Seen(Box::new(snapshot)))
}

/// The ordinary connection released its discovery session. A status read
/// changing Discovering alone cannot release the window's owned session.
pub fn discovery_stopped(app: &mut App) {
    let ended = Update::Discovery {
        owner: app.snapshot.owner.clone(),
        bus_id: app
            .snapshot
            .binding
            .as_ref()
            .map(|binding| binding.bus_id.clone()),
        adapters: vec![],
    };
    app.update(ended);
}

#[must_use]
pub fn crowded(devices: usize) -> App {
    let mut app = app();
    let template = app
        .snapshot
        .device(MOUSE)
        .cloned()
        .expect("the remembered mouse");
    for index in 0..devices {
        let mut device = template.clone();
        device.path = format!("/org/bluez/hci0/dev_found_{index}");
        device.address = format!("00:00:00:00:{:02X}:{:02X}", index / 256, index % 256);
        device.name = format!("Found {index:02}");
        device.paired = false;
        device.connected = false;
        device.signal = Some(-40 - i16::try_from(index).unwrap_or(0));
        app.snapshot.devices.push(device);
    }
    let snapshot = app.snapshot.clone();
    app.update(Update::Seen(Box::new(snapshot)));
    app
}

#[must_use]
pub fn centre_of(app: &App, target: Target) -> (f64, f64) {
    let layout = layout::compute(app);
    let area = match target {
        Target::Power => layout.header.power,
        Target::Files => layout.header.files,
        Target::Adapter => layout.header.next_adapter,
        Target::Search => layout.toolbar.search,
        Target::Filter => layout.toolbar.filter,
        Target::Unnamed => layout.toolbar.unnamed,
        Target::Connect => layout.actions.connect,
        Target::Remember => layout.actions.remember,
        Target::Forget => layout.actions.forget,
        Target::Trust => layout.actions.trust,
        Target::Row(at) => {
            layout
                .list
                .rows
                .iter()
                .find(|row| row.at == at)
                .expect("a row on the window")
                .area
        }
    };
    seeddesk_settings_ui::test_support::rect_centre(area)
}

pub fn press(app: &mut App, target: Target) {
    let (x, y) = centre_of(app, target);
    app.pointer_moved(x, y);
    app.press();
    app.release();
}
