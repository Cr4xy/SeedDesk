//! Settings presentation of native network values.
pub use seeddesk_app_network_manager::model::*;

use crate::service_locale as loc;

pub trait KindPresentation {
    #[must_use]
    fn label(self) -> &'static str;
}
impl KindPresentation for Kind {
    fn label(self) -> &'static str {
        loc::text(match self {
            Self::Ethernet => "Wired",
            Self::Wireless => "Wi-Fi",
            Self::Modem => "Mobile broadband",
            Self::Bridge => "Bridge",
            Self::Bond => "Bond",
            Self::Vlan => "VLAN",
            Self::Tunnel => "Tunnel",
            Self::Loopback => "Loopback",
            Self::Other => "Network device",
        })
    }
}

pub trait StatePresentation {
    #[must_use]
    fn label(self) -> &'static str;
}
impl StatePresentation for State {
    fn label(self) -> &'static str {
        loc::text(match self {
            Self::Unknown => "State unknown",
            Self::Unmanaged => "Not managed here",
            Self::Unavailable => "No cable or no radio",
            Self::Disconnected => "Not connected",
            Self::Connecting => "Connecting",
            Self::NeedsAuthentication => "Waiting for credentials",
            Self::Connected => "Connected",
            Self::Disconnecting => "Disconnecting",
            Self::Failed => "Connection failed",
        })
    }
}

pub trait ReachPresentation {
    #[must_use]
    fn label(self) -> &'static str;
}
impl ReachPresentation for Reach {
    fn label(self) -> &'static str {
        loc::text(match self {
            Self::Unknown => "Reach not checked",
            Self::None => "Offline",
            Self::Portal => "Sign-in needed",
            Self::Limited => "No internet",
            Self::Full => "Online",
        })
    }
}

pub trait SecurityPresentation {
    #[must_use]
    fn label(self) -> &'static str;
}
impl SecurityPresentation for Security {
    fn label(self) -> &'static str {
        match self {
            Self::Open => loc::text("Open"),
            Self::Owe => loc::text("Enhanced Open"),
            Self::Wep => "WEP",
            Self::Wpa => "WPA",
            Self::Wpa2 => "WPA2",
            Self::Wpa3 => "WPA3",
            Self::Enterprise => loc::text("Enterprise"),
        }
    }
}

pub trait NetworkPresentation {
    #[must_use]
    fn band(&self) -> &'static str;
}
impl NetworkPresentation for Network {
    fn band(&self) -> &'static str {
        match self.frequency {
            2_400..=2_500 => loc::text("2.4 GHz"),
            4_900..=5_895 => "5 GHz",
            5_925..=7_125 => "6 GHz",
            _ => "",
        }
    }
}

pub trait DevicePresentation {
    #[must_use]
    fn title(&self) -> String;
}
impl DevicePresentation for Device {
    fn title(&self) -> String {
        match &self.active {
            Some(active) if !active.id.is_empty() => active.id.clone(),
            _ => self.kind.label().to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Active, Device, DevicePresentation as _, Kind, Machine, Network, NetworkPresentation as _,
        Reach, ReachPresentation as _, Saved, Security, SecurityPresentation as _, State,
        WirelessMode,
    };

    fn saved(id: &str, kind: &str, mode: WirelessMode) -> Saved {
        Saved {
            id: id.into(),
            kind: kind.into(),
            mode,
            ..Saved::default()
        }
    }

    #[test]
    fn a_device_is_named_by_the_connection_it_is_running() {
        let mut device = Device {
            kind: Kind::Wireless,
            ..Default::default()
        };
        assert_eq!(device.title(), "Wi-Fi");
        device.active = Some(Active {
            id: "Kitchen".into(),
            ..Default::default()
        });
        assert_eq!(device.title(), "Kitchen");
    }

    #[test]
    fn only_a_device_somebody_would_switch_is_one_this_window_offers() {
        assert!(Kind::Ethernet.is_controllable());
        assert!(Kind::Wireless.is_controllable());
        assert!(!Kind::Loopback.is_controllable());
        assert!(!Kind::Tunnel.is_controllable());
    }

    #[test]
    fn the_states_that_offer_a_button_are_the_ones_the_button_would_work_in() {
        assert!(State::Disconnected.can_connect());
        assert!(State::Failed.can_connect());
        assert!(!State::Connected.can_connect());
        assert!(!State::Unavailable.can_connect());
        assert!(State::Connected.can_disconnect());
        assert!(State::Connecting.can_disconnect());
        assert!(!State::Disconnected.can_disconnect());
        assert!(State::Connecting.is_settling());
        assert!(!State::Connected.is_settling());
    }

    #[test]
    fn a_network_names_its_band_from_the_channel_it_is_on() {
        let at = |frequency| {
            Network {
                frequency,
                ..Default::default()
            }
            .band()
        };
        assert_eq!(at(2_437), "2.4 GHz");
        assert_eq!(at(5_180), "5 GHz");
        assert_eq!(at(0), "");
    }

    #[test]
    fn only_a_passphrase_network_asks_this_window_for_one() {
        assert!(!Security::Open.wants_passphrase());
        assert!(Security::Wpa2.wants_passphrase());
        assert!(Security::Wep.wants_passphrase());
        assert!(
            !Security::Enterprise.wants_passphrase(),
            "an account is more than one line of text"
        );
    }

    #[test]
    fn connect_prefers_the_stored_network_that_is_actually_on_the_air() {
        let device = Device {
            kind: Kind::Wireless,
            networks: vec![
                Network {
                    name: "Guest".into(),
                    strength: 80,
                    ..Default::default()
                },
                Network {
                    name: "Kitchen".into(),
                    strength: 60,
                    saved: Some(saved("Kitchen", "", WirelessMode::default())),
                    ..Default::default()
                },
            ],
            available: vec![saved("Somewhere else", "", WirelessMode::default())],
            ..Default::default()
        };
        assert_eq!(device.best_saved().map(|s| s.id.as_str()), Some("Kitchen"));
    }

    #[test]
    fn a_radio_never_connects_its_own_saved_hotspot() {
        let mut radio = Device {
            kind: Kind::Wireless,
            available: vec![saved(
                "Hotspot",
                "802-11-wireless",
                WirelessMode::AccessPoint,
            )],
            ..Default::default()
        };
        assert!(
            radio.best_saved().is_none(),
            "a hotspot is started from its own guarded sheet"
        );
        radio
            .available
            .push(saved("Hidden", "802-11-wireless", WirelessMode::default()));
        assert_eq!(
            radio.best_saved().map(|s| s.id.as_str()),
            Some("Hidden"),
            "an ordinary profile not on the air, such as a hidden network, still connects"
        );
        let wired = Device {
            kind: Kind::Ethernet,
            available: vec![saved("Office", "802-3-ethernet", WirelessMode::default())],
            ..Default::default()
        };
        assert_eq!(wired.best_saved().map(|s| s.id.as_str()), Some("Office"));
        for (raw, want) in [
            ("", WirelessMode::Infrastructure),
            ("infrastructure", WirelessMode::Infrastructure),
            ("ap", WirelessMode::AccessPoint),
            ("mesh", WirelessMode::Other),
            ("adhoc", WirelessMode::Other),
        ] {
            assert_eq!(WirelessMode::of(raw), want);
        }
    }

    #[test]
    fn a_machine_is_online_when_something_a_person_uses_is_up() {
        let mut machine = Machine {
            devices: vec![
                Device {
                    kind: Kind::Loopback,
                    state: State::Connected,
                    ..Default::default()
                },
                Device {
                    kind: Kind::Ethernet,
                    state: State::Disconnected,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(
            !machine.is_online(),
            "the machine talking to itself is not a network"
        );
        machine.devices[1].state = State::Connected;
        assert!(machine.is_online());
    }

    #[test]
    fn the_machine_names_the_device_traffic_actually_leaves_by() {
        let machine = Machine {
            devices: vec![
                Device {
                    interface: "enp1s0".into(),
                    ..Default::default()
                },
                Device {
                    interface: "wlp2s0".into(),
                    active: Some(Active {
                        default4: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            machine.default_route().map(|d| d.interface.as_str()),
            Some("wlp2s0")
        );
        assert!(machine.device("enp1s0").is_some());
        assert!(machine.device("nothing").is_none());
    }

    #[test]
    fn reach_says_what_a_person_would_say_about_it() {
        assert_eq!(Security::Owe.label(), "Enhanced Open");
        assert_eq!(Reach::Full.label(), "Online");
        assert_eq!(Reach::Portal.label(), "Sign-in needed");
        assert_eq!(Reach::default(), Reach::Unknown);
    }
}
