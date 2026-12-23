//! One machine's worth of sound, for the checks that need a window with
//! something in it.
//!
//! Everything here is what a real sound server describes: two outputs, one of
//! which has connectors and belongs to a card, the monitor each output brings
//! with it, one microphone, one program playing and one program listening.
//! A USB microphone with controls of its own, as a driver offers it over the
//! device-controls channel, can be plugged in beside them.

use crate::pages::sound::hardware::{DeviceKey, Offered};
use crate::pages::sound::host::World;
use seeddesk_app_services::device_controls::{
    Choice, Control, Device, Group, Kind, Rgb, Unit, Usb, Value,
};
use seeddesk_sound::protocol::{
    Availability, CardInfo, CardProfile, DeviceInfo, Port, RunState, ServerInfo, StreamInfo,
};
use seeddesk_sound::wire::{SampleSpec, NORMAL_VOLUME};

/// The card both built-in devices belong to.
pub const CARD: u32 = 4;
pub const MICROPHONE_CARD: u32 = 7;
pub const MICROPHONE_INPUT: u32 = 3;
/// The window's number for the same microphone's own controls.
pub const MICROPHONE_NUMBER: u32 = 13;
pub const MICROPHONE_CONNECTION: u64 = 1;
/// The USB serial the microphone's descriptor states, which the sound server
/// repeats in its description of the card.
pub const MICROPHONE_SERIAL: &str = "DM-5eed5eed";

fn stereo() -> SampleSpec {
    SampleSpec {
        format: 3,
        channels: 2,
        rate: 48000,
    }
}

fn speakers() -> DeviceInfo {
    DeviceInfo {
        owner_module: seeddesk_sound::wire::INVALID_INDEX,
        index: 0,
        name: "alsa_output.analog-stereo".to_owned(),
        description: "Built-in Speakers".to_owned(),
        sample_spec: stereo(),
        channel_map: vec![1, 2],
        volume: vec![NORMAL_VOLUME, NORMAL_VOLUME],
        muted: false,
        monitor: 0,
        monitor_name: Some("alsa_output.analog-stereo.monitor".to_owned()),
        driver: Some("module-alsa-card.c".to_owned()),
        flags: 0,
        properties: vec![
            ("device.bus".to_owned(), "pci".to_owned()),
            (
                "device.description".to_owned(),
                "Built-in Speakers".to_owned(),
            ),
        ],
        state: RunState::Running,
        card: CARD,
        ports: vec![
            Port {
                name: "analog-output-speaker".to_owned(),
                description: "Speakers".to_owned(),
                priority: 10000,
                availability: Availability::Plugged,
            },
            Port {
                name: "analog-output-headphones".to_owned(),
                description: "Headphones".to_owned(),
                priority: 9000,
                availability: Availability::Unplugged,
            },
        ],
        active_port: Some("analog-output-speaker".to_owned()),
    }
}

fn screen() -> DeviceInfo {
    DeviceInfo {
        index: 1,
        name: "alsa_output.hdmi-stereo".to_owned(),
        description: "Screen".to_owned(),
        sample_spec: stereo(),
        channel_map: vec![1, 2],
        volume: vec![NORMAL_VOLUME / 2, NORMAL_VOLUME / 2],
        muted: true,
        monitor: 1,
        monitor_name: Some("alsa_output.hdmi-stereo.monitor".to_owned()),
        driver: Some("module-alsa-card.c".to_owned()),
        state: RunState::Suspended,
        card: CARD,
        ..DeviceInfo::default()
    }
}

fn microphone() -> DeviceInfo {
    DeviceInfo {
        index: 0,
        name: "alsa_input.analog-stereo".to_owned(),
        description: "Built-in Microphone".to_owned(),
        sample_spec: stereo(),
        channel_map: vec![1, 2],
        volume: vec![NORMAL_VOLUME, NORMAL_VOLUME],
        monitor: seeddesk_sound::wire::INVALID_INDEX,
        driver: Some("module-alsa-card.c".to_owned()),
        state: RunState::Idle,
        card: CARD,
        ..DeviceInfo::default()
    }
}

fn monitor_of(sink: &DeviceInfo, index: u32) -> DeviceInfo {
    DeviceInfo {
        index,
        name: format!("{}.monitor", sink.name),
        description: format!("Monitor of {}", sink.label()),
        sample_spec: stereo(),
        channel_map: vec![1, 2],
        volume: vec![NORMAL_VOLUME, NORMAL_VOLUME],
        monitor: sink.index,
        monitor_name: Some(sink.name.clone()),
        driver: Some("module-alsa-card.c".to_owned()),
        state: RunState::Idle,
        card: seeddesk_sound::wire::INVALID_INDEX,
        ..DeviceInfo::default()
    }
}

fn control(id: &str, label: &str, kind: Kind, value: Value) -> Control {
    Control {
        id: id.to_owned(),
        label: label.to_owned(),
        enabled: true,
        kind,
        value,
    }
}

fn percent(id: &str, label: &str, value: i64) -> Control {
    control(
        id,
        label,
        Kind::Integer {
            minimum: 0,
            maximum: 100,
            step: 1,
            decimals: 0,
            unit: Unit::Percent,
        },
        Value::Integer(value),
    )
}

#[must_use]
pub fn desk_microphone() -> Offered {
    let mut gain = control(
        "gain",
        "Gain",
        Kind::Integer {
            minimum: 0,
            maximum: 3600,
            step: 100,
            decimals: 2,
            unit: Unit::Decibel,
        },
        Value::Integer(2000),
    );
    gain.enabled = false;
    let mut firmware = control(
        "firmware",
        "Firmware",
        Kind::Text,
        Value::Text("2.1".into()),
    );
    firmware.enabled = false;
    Offered {
        number: MICROPHONE_NUMBER,
        key: DeviceKey {
            driver: "desk-microphone".to_owned(),
            connection: MICROPHONE_CONNECTION,
            device: "microphone-13".to_owned(),
        },
        device: Device {
            id: "microphone-13".to_owned(),
            name: "Desk Microphone".to_owned(),
            usb: Some(Usb {
                sysfs: "/sys/devices/pci0000:00/0000:00:1d.0/usb3/3-2".to_owned(),
                serial: MICROPHONE_SERIAL.to_owned(),
            }),
            problem: None,
            groups: vec![
                Group {
                    label: String::new(),
                    controls: vec![
                        gain,
                        control(
                            "self-adjust",
                            "Sets its own gain",
                            Kind::Boolean,
                            Value::Boolean(true),
                        ),
                        percent("monitor", "Headphone mix", 100),
                        firmware,
                    ],
                },
                Group {
                    label: "Ring".to_owned(),
                    controls: vec![
                        control(
                            "ring",
                            "Show",
                            Kind::Choice {
                                choices: vec![
                                    Choice {
                                        id: "steady".to_owned(),
                                        label: "Steady".to_owned(),
                                    },
                                    Choice {
                                        id: "off".to_owned(),
                                        label: "Off".to_owned(),
                                    },
                                ],
                            },
                            Value::Choice("steady".to_owned()),
                        ),
                        control(
                            "colour",
                            "Colour",
                            Kind::Colour,
                            Value::Colour(Rgb::new(0, 200, 80)),
                        ),
                    ],
                },
            ],
        },
    }
}

#[must_use]
pub fn machine_with_microphone() -> World {
    let mut world = machine();
    world.cards.push(CardInfo {
        index: MICROPHONE_CARD,
        name: "alsa_card.usb-Example_Desk_Microphone-00".to_owned(),
        driver: Some("module-alsa-card.c".to_owned()),
        profiles: vec![CardProfile {
            name: "input:mono-fallback".to_owned(),
            description: "Mono Input".to_owned(),
            sinks: 0,
            sources: 1,
            priority: 100,
            available: true,
        }],
        active_profile: Some("input:mono-fallback".to_owned()),
        properties: vec![
            (
                "device.description".to_owned(),
                "Desk Microphone".to_owned(),
            ),
            ("alsa.card".to_owned(), MICROPHONE_CARD.to_string()),
            (
                "device.serial".to_owned(),
                format!("Example_Desk_Microphone_{MICROPHONE_SERIAL}"),
            ),
        ],
    });
    world.inputs.push(DeviceInfo {
        index: MICROPHONE_INPUT,
        name: "alsa_input.usb-Example_Desk_Microphone-00.mono-fallback".to_owned(),
        description: "Desk Microphone Mono".to_owned(),
        sample_spec: SampleSpec {
            format: 3,
            channels: 1,
            rate: 48000,
        },
        channel_map: vec![0],
        volume: vec![NORMAL_VOLUME],
        monitor: seeddesk_sound::wire::INVALID_INDEX,
        driver: Some("module-alsa-card.c".to_owned()),
        state: RunState::Idle,
        card: MICROPHONE_CARD,
        properties: vec![("device.bus".to_owned(), "usb".to_owned())],
        ..DeviceInfo::default()
    });
    world
}

#[must_use]
pub fn machine() -> World {
    let speakers = speakers();
    let screen = screen();
    World {
        instance: 1,
        cookie: 1,
        server: Some(ServerInfo {
            package: "pulseaudio".to_owned(),
            version: "16.1".to_owned(),
            host: "seedhost".to_owned(),
            sample_spec: stereo(),
            default_sink: Some(speakers.name.clone()),
            default_source: Some(microphone().name.clone()),
        }),
        version: seeddesk_sound::protocol::VERSION_LADDER[0],
        inputs: vec![
            microphone(),
            monitor_of(&speakers, 1),
            monitor_of(&screen, 2),
        ],
        outputs: vec![speakers, screen],
        playback: vec![StreamInfo {
            owner_module: seeddesk_sound::wire::INVALID_INDEX,
            index: 7,
            name: "Ein Lied".to_owned(),
            client: 3,
            device: 0,
            sample_spec: stereo(),
            volume: vec![NORMAL_VOLUME * 3 / 4, NORMAL_VOLUME * 3 / 4],
            muted: false,
            corked: false,
            has_volume: true,
            volume_writable: true,
            properties: vec![("application.name".to_owned(), "Firefox".to_owned())],
        }],
        recording: vec![StreamInfo {
            owner_module: seeddesk_sound::wire::INVALID_INDEX,
            index: 2,
            name: "Anruf".to_owned(),
            client: 5,
            device: 0,
            sample_spec: stereo(),
            volume: vec![NORMAL_VOLUME],
            muted: true,
            corked: true,
            has_volume: true,
            volume_writable: false,
            properties: vec![("application.name".to_owned(), "Telefon".to_owned())],
        }],
        cards: vec![CardInfo {
            index: CARD,
            name: "alsa_card.pci-0000_00_1f.3".to_owned(),
            driver: Some("module-alsa-card.c".to_owned()),
            profiles: vec![
                CardProfile {
                    name: "output:analog-stereo+input:analog-stereo".to_owned(),
                    description: "Analogue Stereo Duplex".to_owned(),
                    sinks: 1,
                    sources: 1,
                    priority: 6500,
                    available: true,
                },
                CardProfile {
                    name: "off".to_owned(),
                    description: "Off".to_owned(),
                    sinks: 0,
                    sources: 0,
                    priority: 0,
                    available: true,
                },
                CardProfile {
                    name: "output:hdmi-stereo".to_owned(),
                    description: "Digital Stereo (HDMI) Output".to_owned(),
                    sinks: 1,
                    sources: 0,
                    priority: 5900,
                    available: false,
                },
            ],
            active_profile: Some("output:analog-stereo+input:analog-stereo".to_owned()),
            properties: vec![("device.description".to_owned(), "Built-in Audio".to_owned())],
        }],
        usb_devices: std::collections::BTreeMap::new(),
        unreadable: Vec::new(),
        applied: 0,
    }
}

/// Files owned by one test, including cleanup when an assertion unwinds.
pub struct Scratch(seeddesk_app_storage::test_support::Directory);

impl Scratch {
    pub fn new(label: &str) -> Self {
        Self(seeddesk_app_storage::test_support::Directory::new(label))
    }
}

impl std::ops::Deref for Scratch {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0.path
    }
}
