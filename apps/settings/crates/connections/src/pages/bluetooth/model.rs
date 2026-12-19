//! Settings presentation of native Bluetooth observations.
pub use seeddesk_app_bluetooth::model::*;
#[cfg(test)]
use seeddesk_app_services::obex_protocol::ProviderId;

use crate::service_locale::text as tr;

pub trait KindPresentation {
    #[must_use]
    fn word(self) -> Option<&'static str>;
}
impl KindPresentation for Kind {
    fn word(self) -> Option<&'static str> {
        Some(tr(match self {
            Self::Headphones => "Headphones",
            Self::Speaker => "Speaker",
            Self::Microphone => "Microphone",
            Self::Phone => "Phone",
            Self::Computer => "Computer",
            Self::Mouse => "Mouse",
            Self::Keyboard => "Keyboard",
            Self::Gamepad => "Game controller",
            Self::Tablet => "Tablet",
            Self::Printer => "Printer",
            Self::Camera => "Camera",
            Self::Display => "Screen",
            Self::Watch => "Watch",
            Self::Car => "Car",
            Self::Unknown => return None,
        }))
    }
}

pub trait DevicePresentation {
    fn display_name(&self) -> &str;
    #[must_use]
    fn reach_word(&self) -> &'static str;
    #[must_use]
    fn matches(&self, search: &seeddesk_app_ui::search::Query) -> bool;
}
impl DevicePresentation for Device {
    fn display_name(&self) -> &str {
        if !self.named && self.address.is_empty() {
            tr("Unnamed device")
        } else {
            &self.name
        }
    }
    /// How far off it is, or that it is connected: a connected device need
    /// not be advertising, and one that is not is still right here.
    fn reach_word(&self) -> &'static str {
        if self.connected {
            tr("connected")
        } else {
            signal_word(self.signal)
        }
    }
    fn matches(&self, search: &seeddesk_app_ui::search::Query) -> bool {
        search.matches_any([
            self.name.as_str(),
            self.address.as_str(),
            self.kind.word().unwrap_or_default(),
        ])
    }
}

pub trait StatePresentation {
    #[must_use]
    fn heading(self) -> &'static str;
    #[must_use]
    fn word(self) -> &'static str;
}
impl StatePresentation for State {
    fn heading(self) -> &'static str {
        tr(match self {
            Self::Connected => "Connected",
            Self::Remembered => "Remembered",
            Self::Nearby => "Nearby",
        })
    }
    fn word(self) -> &'static str {
        tr(match self {
            Self::Connected => "Connected",
            Self::Remembered => "Remembered",
            Self::Nearby => "Not remembered",
        })
    }
}

pub trait SnapshotPresentation {
    #[must_use]
    fn ordered(&self, adapter: &str) -> Vec<&Device>;
}
impl SnapshotPresentation for Snapshot {
    /// Do not sort by signal strength; RSSI churn would reorder the list on every scan.
    fn ordered(&self, adapter: &str) -> Vec<&Device> {
        let mut devices: Vec<_> = self
            .devices
            .iter()
            .filter(|d| d.adapter == adapter)
            .collect();
        devices.sort_by(|l, r| {
            l.state()
                .cmp(&r.state())
                .then_with(|| l.name.to_lowercase().cmp(&r.name.to_lowercase()))
                .then_with(|| l.address.cmp(&r.address))
                .then_with(|| l.path.cmp(&r.path))
        });
        devices
    }
}

/// A signal reading as a person reads it: how far off it is, not how many dBm.
#[must_use]
pub fn signal_word(signal: Option<i16>) -> &'static str {
    tr(match signal {
        None => "not heard from",
        Some(-55..=i16::MAX) => "very close",
        Some(-67..=-56) => "close",
        Some(-78..=-68) => "in range",
        Some(_) => "far away",
    })
}
#[cfg(test)]
mod tests {
    use super::{signal_word, Adapter, Device, Kind, ProviderId, ServiceBinding, Snapshot, State};
    use super::{DevicePresentation as _, KindPresentation as _, SnapshotPresentation as _};

    fn device(name: &str, state: State, signal: Option<i16>) -> Device {
        Device {
            path: format!("/org/bluez/hci0/dev_{name}"),
            adapter: "/org/bluez/hci0".to_owned(),
            address: "00:11:22:33:44:55".to_owned(),
            name: name.to_owned(),
            named: true,
            kind: Kind::Headphones,
            paired: matches!(state, State::Connected | State::Remembered),
            trusted: false,
            connected: state == State::Connected,
            signal,
            battery: None,
        }
    }

    fn snap(devices: Vec<Device>) -> Snapshot {
        Snapshot {
            devices,
            ..Snapshot::default()
        }
    }

    fn ordered_names(snapshot: &Snapshot) -> Vec<&str> {
        snapshot
            .ordered("/org/bluez/hci0")
            .into_iter()
            .map(|d| d.name.as_str())
            .collect()
    }

    #[test]
    fn an_icon_name_becomes_a_word_somebody_would_say() {
        assert_eq!(Kind::from_icon("audio-headset"), Kind::Headphones);
        assert_eq!(Kind::from_icon("input-mouse"), Kind::Mouse);
        assert_eq!(
            Kind::from_icon("input-gaming").word(),
            Some("Game controller")
        );
        assert_eq!(Kind::from_icon("something-else"), Kind::Unknown);
        assert_eq!(Kind::Unknown.word(), None);
    }

    #[test]
    fn the_list_puts_what_is_connected_first_and_then_goes_by_name() {
        let mut snapshot = snap(vec![
            device("far", State::Nearby, Some(-85)),
            device("near", State::Nearby, Some(-45)),
            device("silent", State::Nearby, None),
            device("kept", State::Remembered, Some(-70)),
            device("live", State::Connected, None),
        ]);
        snapshot.adapters.push(Adapter {
            path: "/org/bluez/hci0".into(),
            ..Adapter::default()
        });
        assert_eq!(
            ordered_names(&snapshot),
            ["live", "kept", "far", "near", "silent"]
        );
        assert_eq!(snapshot.answered("/org/bluez/hci0"), 3);
    }

    /// A search reports a new signal for nearly every device on every read.
    /// The order the list stands in must not follow it.
    #[test]
    fn a_changing_signal_never_reorders_the_list() {
        let mut snapshot = snap(vec![
            device("Beta", State::Nearby, Some(-80)),
            device("alpha", State::Nearby, Some(-40)),
        ]);
        assert_eq!(ordered_names(&snapshot), ["alpha", "Beta"]);
        snapshot.devices[0].signal = Some(-30);
        snapshot.devices[1].signal = Some(-95);
        assert_eq!(ordered_names(&snapshot), ["alpha", "Beta"]);
    }

    #[test]
    fn a_connected_device_is_said_to_be_connected_rather_than_unheard() {
        assert_eq!(
            device("live", State::Connected, None).reach_word(),
            "connected"
        );
        assert_eq!(
            device("near", State::Nearby, None).reach_word(),
            "not heard from"
        );
        assert_eq!(
            device("near", State::Nearby, Some(-40)).reach_word(),
            "very close"
        );
    }

    #[test]
    fn a_device_on_another_adapter_is_not_on_this_adapters_list() {
        let mut other = device("other", State::Nearby, Some(-50));
        other.adapter = "/org/bluez/hci1".to_owned();
        let snapshot = snap(vec![device("mine", State::Nearby, Some(-60)), other]);
        assert_eq!(ordered_names(&snapshot), ["mine"]);
    }

    #[test]
    fn exchange_selection_uses_the_stamped_provider_and_actual_adapter_membership() {
        let mut snapshot = Snapshot {
            binding: ServiceBinding::new("a".repeat(32), ":1.8".into()),
            provider: Some(ProviderId {
                bus_epoch: 7,
                unique_owner: ":1.8".into(),
            }),
            adapters: vec![Adapter {
                path: "/org/bluez/hci0".into(),
                ..Adapter::default()
            }],
            devices: vec![Device {
                path: "/org/bluez/hci0/device_actual".into(),
                adapter: "/org/bluez/hci0".into(),
                address: "AA:BB:CC:DD:EE:FF".into(),
                ..Device::default()
            }],
            ..Snapshot::default()
        };
        let (device, binding) = snapshot
            .exchange_device("/org/bluez/hci0/device_actual")
            .unwrap();
        assert_eq!(device.bluez, *snapshot.provider.as_ref().unwrap());
        assert_eq!(device.device_path, snapshot.devices[0].path);
        assert_eq!(device.adapter_path, snapshot.adapters[0].path);
        assert_eq!(binding, *snapshot.binding.as_ref().unwrap());
        assert!(snapshot
            .exchange_device("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF")
            .is_none());
        snapshot.adapters.clear();
        assert!(snapshot.exchange_device(&device.device_path).is_none());
        snapshot.provider.as_mut().unwrap().unique_owner = ":1.9".into();
        assert!(snapshot.exchange_context().is_none());
    }

    #[test]
    fn the_filter_reaches_the_name_the_address_and_the_kind() {
        let alias = device("Desk headset", State::Nearby, None);
        assert!(alias.matches(&seeddesk_app_ui::search::Query::new("desk headset")));
        let device = device("Studio Headset", State::Nearby, None);
        let matches = |typed: &str| device.matches(&seeddesk_app_ui::search::Query::new(typed));
        for query in [
            "",
            "  ",
            "studio",
            "HEAD",
            "33:44",
            "headphones",
            "headset studio",
        ] {
            assert!(matches(query), "{query:?} should match");
        }
        assert!(!matches("mouse"));
    }

    #[test]
    fn the_meter_reads_the_way_a_dbm_figure_reads() {
        for (signal, expected) in [(-30, 4), (-60, 3), (-70, 2), (-85, 1), (-99, 0)] {
            assert_eq!(
                device("x", State::Nearby, Some(signal)).bars(),
                Some(expected)
            );
        }
        assert_eq!(device("x", State::Nearby, None).bars(), None);
    }

    #[test]
    fn a_signal_is_said_in_words_rather_than_in_decibels() {
        assert_eq!(signal_word(None), "not heard from");
        assert_eq!(signal_word(Some(-40)), "very close");
        assert_eq!(signal_word(Some(-95)), "far away");
    }
}
