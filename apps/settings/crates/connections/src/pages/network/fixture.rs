//! Explicit page fixture, fed only by raw native observations.
use super::{app::App, model::Counters, theme};
#[allow(unused_imports)]
use crate::pages::network::enterprise::MethodPresentation as _;
#[allow(unused_imports)]
use crate::pages::network::model::{
    DevicePresentation as _, KindPresentation as _, NetworkPresentation as _,
    ReachPresentation as _, SecurityPresentation as _, StatePresentation as _,
};
pub use seeddesk_app_network_manager::fixture::*;
use std::time::{Duration, Instant};
#[must_use]
pub fn window() -> App {
    let mut app = App::for_test();
    app.describe(described(), 0);
    app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
    app
}

pub fn add_wired_devices(machine: &mut super::model::Machine, total: usize) {
    let wired = machine.devices[1].clone();
    for index in 2..total {
        let mut device = wired.clone();
        device.path = format!("/device/{index}");
        device.interface = format!("eth{index}");
        machine.devices.push(device);
    }
}

#[must_use]
pub fn crowded_devices(total: usize) -> super::model::Machine {
    let mut machine = described();
    add_wired_devices(&mut machine, total);
    machine
}

#[must_use]
pub fn enterprise_window() -> App {
    let mut app = App::for_test();
    let mut machine = described();
    machine.devices[0].networks[1].security = super::model::Security::Enterprise;
    app.describe(machine, 0);
    app.activate(super::app::Target::Network(1));
    app
}

#[must_use]
pub fn carrying() -> App {
    let mut app = App::for_test();
    let start = Instant::now();
    let mut total = Counters::default();
    for second in 0..=CARRIED.len() {
        if let Some((received, sent)) = second.checked_sub(1).map(|at| CARRIED[at]) {
            total.received += received;
            total.sent += sent;
        }
        let mut machine = described();
        for device in &mut machine.devices {
            if device.interface == CARRYING {
                device.counters = total;
            }
        }
        app.absorb(machine, 0, start + Duration::from_secs(second as u64));
    }
    app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
    app
}
