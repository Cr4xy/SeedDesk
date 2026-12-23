//! What the sound page shows when the scripted footage recorder started it
//! (`docs/agents/reference/FOOTAGE.md`, "Settings' Sound page").
//!
//! A recording runs sealed, with no sound server, and the page would say
//! there is none answering. It shows an ordinary computer instead: a stand-in
//! sound server ([`Machine`]) with built-in speakers and microphone, a screen
//! that plays over its cable, the monitors a server makes of both outputs and
//! the card they belong to. Nothing of the recording machine's sound is read,
//! and the description is the same in every take: a fixed value, which only
//! the hand changes.
//!
//! The stand-in answers on the window's own loop, at once: a change the hand
//! makes is carried out and described again before the page draws, so it
//! reaches the frame in which the hand made it, however fast the recording
//! machine is. Changes are kept for the recording. Mono listening runs the
//! very transaction a real server is given (`seeddesk_sound::listening`), the
//! stand-in playing the server's part: it loads the remap module, which
//! publishes a mono output made from the chosen one, and unloads it again.
//!
//! A device a driver offers controls for over the device-controls channel is
//! a USB device the machine has plugged in. A real sound server makes a card
//! of such a device, which is what the page stands its controls beside, so
//! the stand-in plugs in one card with one input for every USB device the
//! drivers offer, stating the serial the driver states ([`Machine::plug`]).
//! It never names the card's kernel number, so the page never looks for the
//! card on the recording machine.
//!
//! The page knows it is recorded by the recorder's clock ([`recording`]),
//! which only the footage build of the shared toolkit reads; the stand-in is
//! compiled into every build, tested with the page, and taken by none but a
//! recording.

use seeddesk_sound::listening::{self, Mixer};
use seeddesk_sound::protocol::{
    Availability, CardInfo, CardProfile, DeviceInfo, Port, RunState, ServerInfo, StreamInfo,
};
use seeddesk_sound::wire::{SampleSpec, INVALID_INDEX};
use seeddesk_sound::{Command, DeviceKind};
use std::io;

use super::hardware::Offered;
use super::host::{Order, Update, World};

/// Whether the footage recorder started this window: its clock is the one
/// the window reads.
#[must_use]
pub fn recording() -> bool {
    seeddesk_app_window::footage::wall().is_some()
}

/// The built-in card both built-in devices belong to.
const CARD: u32 = 0;
/// The first number a plugged-in USB card, and its input, is given.
const FIRST_PLUGGED: u32 = 10;
const SPEAKER_PERCENT: u32 = 64;
const SCREEN_PERCENT: u32 = 100;
const MICROPHONE_PERCENT: u32 = 80;

const SPEAKERS: &str = "alsa_output.pci-0000_00_1f.3.analog-stereo";
const SCREEN: &str = "alsa_output.pci-0000_00_1f.3.hdmi-stereo";
const MICROPHONE: &str = "alsa_input.pci-0000_00_1f.3.analog-stereo";
const ALSA: &str = "module-alsa-card.c";
/// The number the first module the hand has loaded is given; later ones
/// count on from the highest loaded.
const FIRST_MODULE: u32 = 30;
const REMAP: &str = "module-remap-sink.c";

/// One recording's sound server.
#[derive(Clone, Debug)]
pub struct Machine {
    world: World,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    #[must_use]
    pub fn new() -> Self {
        Self { world: built_in() }
    }

    #[must_use]
    pub fn world(&self) -> World {
        self.world.clone()
    }

    /// Plugs in a card for every USB device in `offered` that has none yet,
    /// and takes out the card of every one no longer offered. True when
    /// anything changed, which the page is then told.
    pub fn plug(&mut self, offered: &[Offered]) -> bool {
        let wanted: Vec<(String, &Offered)> = offered
            .iter()
            .filter(|offered| offered.device.usb.is_some())
            .map(|offered| (card_name(&offered.device.name), offered))
            .collect();
        let gone: Vec<u32> = self
            .world
            .cards
            .iter()
            .filter(|card| card.index >= FIRST_PLUGGED)
            .filter(|card| wanted.iter().all(|(name, _)| *name != card.name))
            .map(|card| card.index)
            .collect();
        self.world.cards.retain(|card| !gone.contains(&card.index));
        self.world
            .inputs
            .retain(|input| !gone.contains(&input.card));
        let mut changed = !gone.is_empty();
        for (name, offered) in wanted {
            if self.world.cards.iter().any(|card| card.name == name) {
                continue;
            }
            let index = (FIRST_PLUGGED..)
                .find(|index| {
                    self.world.cards.iter().all(|card| card.index != *index)
                        && self.world.inputs.iter().all(|input| input.index != *index)
                })
                .unwrap_or(FIRST_PLUGGED);
            let (card, input) = usb_card(index, &name, offered);
            self.world.cards.push(card);
            self.world.inputs.push(input);
            changed = true;
        }
        changed
    }

    /// Carries out what the window asked, and says what the window is to
    /// hear because of it: a refusal, if any, and the machine as it now is,
    /// stating that it includes the order.
    pub fn carry_out(&mut self, order: &Order) -> Vec<Update> {
        self.world.applied = self.world.applied.max(order.sequence);
        let mut heard = Vec::new();
        let ours = order.command == Command::Reread
            || (order.instance == self.world.instance && order.still_named_in(&self.world));
        if ours && !apply(&mut self.world, &order.command) {
            heard.push(Update::Refused(crate::service_locale::deferred(
                "Mono listening could not be changed.",
                &[],
            )));
        }
        heard.push(Update::Described(Box::new(self.world())));
        heard
    }
}

/// Carries out one command on the machine. False for one the stand-in
/// refuses; a command naming something the machine does not have changes
/// nothing, as the server's description then shows.
fn apply(world: &mut World, command: &Command) -> bool {
    match command {
        Command::DeviceVolume {
            kind,
            index,
            channels,
        } => {
            if let Some(device) = world.device_mut(*kind, *index) {
                if channels.len() == device.volume.len() {
                    device.volume.clone_from(channels);
                }
            }
        }
        Command::DeviceMute { kind, index, muted } => {
            if let Some(device) = world.device_mut(*kind, *index) {
                device.muted = *muted;
            }
        }
        Command::Suspend {
            kind,
            index,
            suspended,
        } => {
            if let Some(device) = world.device_mut(*kind, *index) {
                device.state = if *suspended {
                    RunState::Suspended
                } else {
                    RunState::Idle
                };
            }
        }
        Command::MakeDefault { kind, name } => {
            if world
                .devices(*kind)
                .iter()
                .any(|device| device.name == *name)
            {
                if let Some(server) = world.server.as_mut() {
                    match kind {
                        DeviceKind::Output => server.default_sink = Some(name.clone()),
                        DeviceKind::Input => server.default_source = Some(name.clone()),
                    }
                }
            }
        }
        Command::ChoosePort { kind, index, port } => {
            if let Some(device) = world.device_mut(*kind, *index) {
                if device.ports.iter().any(|offered| offered.name == *port) {
                    device.active_port = Some(port.clone());
                }
            }
        }
        Command::StreamVolume {
            kind,
            index,
            channels,
        } => {
            if let Some(stream) = world.stream_mut(*kind, *index) {
                if channels.len() == stream.volume.len() {
                    stream.volume.clone_from(channels);
                }
            }
        }
        Command::StreamMute { kind, index, muted } => {
            if let Some(stream) = world.stream_mut(*kind, *index) {
                stream.muted = *muted;
            }
        }
        Command::MoveStream {
            kind,
            index,
            device,
        } => {
            if world.device(kind.device_kind(), *device).is_some() {
                if let Some(stream) = world.stream_mut(*kind, *index) {
                    stream.device = *device;
                }
            }
        }
        Command::EndStream { kind, index } => {
            world
                .streams_mut(*kind)
                .retain(|stream| stream.index != *index);
        }
        Command::ChooseProfile { card, profile } => {
            if let Some(card) = world.card_mut(*card) {
                if card.profiles.iter().any(|offered| offered.name == *profile) {
                    card.active_profile = Some(profile.clone());
                }
            }
        }
        Command::Mono { output, enabled } => {
            let Some(name) = world
                .device(DeviceKind::Output, *output)
                .map(|device| device.name.clone())
            else {
                return true;
            };
            return listening::change_mono_with(&mut Server { world }, *output, &name, *enabled)
                .is_ok();
        }
        Command::Reread => {}
    }
    true
}

/// The stand-in's part in mono listening: what a sound server answers the
/// transaction `seeddesk_sound::listening` gives it, the remap module's
/// output published as soon as the module is loaded.
struct Server<'a> {
    world: &'a mut World,
}

impl Mixer for Server<'_> {
    fn outputs(&mut self) -> io::Result<Vec<DeviceInfo>> {
        Ok(self.world.outputs.clone())
    }

    fn playback(&mut self) -> io::Result<Vec<StreamInfo>> {
        Ok(self.world.playback.clone())
    }

    fn server(&mut self) -> io::Result<ServerInfo> {
        self.world
            .server
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no sound server"))
    }

    fn change(&mut self, command: Command) -> io::Result<()> {
        if matches!(command, Command::Mono { .. }) || !apply(self.world, &command) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "not a change the server is given",
            ));
        }
        Ok(())
    }

    fn load(&mut self, master: &DeviceInfo) -> io::Result<u32> {
        let module = self
            .world
            .outputs
            .iter()
            .map(|output| output.owner_module)
            .filter(|module| *module != INVALID_INDEX)
            .max()
            .map_or(FIRST_MODULE, |highest| highest + 1);
        let (output, monitor) = remapped(
            master,
            module,
            free_index(&self.world.outputs),
            free_index(&self.world.inputs),
        );
        self.world.outputs.push(output);
        self.world.inputs.push(monitor);
        Ok(module)
    }

    fn unload(&mut self, module: u32) -> io::Result<()> {
        let gone: Vec<u32> = self
            .world
            .outputs
            .iter()
            .filter(|output| output.owner_module == module)
            .map(|output| output.index)
            .collect();
        self.world
            .outputs
            .retain(|output| output.owner_module != module);
        self.world
            .inputs
            .retain(|input| input.owner_module != module || !gone.contains(&input.monitor));
        Ok(())
    }

    fn wait_for_output_change(&mut self) -> io::Result<()> {
        // A load publishes its output at once: nothing more will come.
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the stand-in published no output for the module",
        ))
    }
}

fn free_index(devices: &[DeviceInfo]) -> u32 {
    (FIRST_PLUGGED..)
        .find(|index| devices.iter().all(|device| device.index != *index))
        .unwrap_or(FIRST_PLUGGED)
}

/// The output `module-remap-sink` makes of `master` for mono listening, as
/// its arguments describe it, and that output's monitor: one channel, on no
/// card.
fn remapped(
    master: &DeviceInfo,
    module: u32,
    index: u32,
    monitor: u32,
) -> (DeviceInfo, DeviceInfo) {
    let name = listening::sink_name(master);
    let output = DeviceInfo {
        index,
        owner_module: module,
        name: name.clone(),
        description: listening::DESCRIPTION.to_owned(),
        sample_spec: mono(),
        channel_map: vec![0],
        volume: vec![seeddesk_sound::protocol::volume_of(100)],
        monitor,
        monitor_name: Some(format!("{name}.monitor")),
        driver: Some(REMAP.to_owned()),
        properties: vec![
            (
                "device.description".to_owned(),
                listening::DESCRIPTION.to_owned(),
            ),
            (
                listening::OWNER.to_owned(),
                listening::OWNER_VALUE.to_owned(),
            ),
            (listening::MASTER.to_owned(), master.name.clone()),
        ],
        state: RunState::Idle,
        card: INVALID_INDEX,
        ..DeviceInfo::default()
    };
    let heard = DeviceInfo {
        index: monitor,
        owner_module: module,
        name: format!("{name}.monitor"),
        description: format!("Monitor of {}", listening::DESCRIPTION),
        sample_spec: mono(),
        channel_map: vec![0],
        volume: vec![seeddesk_sound::protocol::volume_of(100)],
        monitor: index,
        monitor_name: Some(name),
        driver: Some(REMAP.to_owned()),
        state: RunState::Idle,
        card: INVALID_INDEX,
        ..DeviceInfo::default()
    };
    (output, heard)
}

fn stereo() -> SampleSpec {
    SampleSpec {
        format: 3,
        channels: 2,
        rate: 48000,
    }
}

fn mono() -> SampleSpec {
    SampleSpec {
        format: 3,
        channels: 1,
        rate: 48000,
    }
}

fn stereo_at(percent: u32) -> Vec<u32> {
    let volume = seeddesk_sound::protocol::volume_of(percent);
    vec![volume, volume]
}

fn port(name: &str, description: &str, priority: u32, availability: Availability) -> Port {
    Port {
        name: name.to_owned(),
        description: description.to_owned(),
        priority,
        availability,
    }
}

fn profile(name: &str, description: &str, sinks: u32, sources: u32, priority: u32) -> CardProfile {
    CardProfile {
        name: name.to_owned(),
        description: description.to_owned(),
        sinks,
        sources,
        priority,
        available: true,
    }
}

fn output(index: u32, name: &str, description: &str, percent: u32) -> DeviceInfo {
    DeviceInfo {
        index,
        owner_module: INVALID_INDEX,
        name: name.to_owned(),
        description: description.to_owned(),
        sample_spec: stereo(),
        channel_map: vec![1, 2],
        volume: stereo_at(percent),
        muted: false,
        monitor: index + 1,
        monitor_name: Some(format!("{name}.monitor")),
        driver: Some(ALSA.to_owned()),
        properties: vec![
            ("device.bus".to_owned(), "pci".to_owned()),
            ("device.description".to_owned(), description.to_owned()),
        ],
        state: RunState::Idle,
        card: CARD,
        ..DeviceInfo::default()
    }
}

fn monitor_of(output: &DeviceInfo) -> DeviceInfo {
    DeviceInfo {
        index: output.monitor,
        owner_module: INVALID_INDEX,
        name: format!("{}.monitor", output.name),
        description: format!("Monitor of {}", output.label()),
        sample_spec: stereo(),
        channel_map: vec![1, 2],
        volume: stereo_at(100),
        monitor: output.index,
        monitor_name: Some(output.name.clone()),
        driver: Some(ALSA.to_owned()),
        state: RunState::Idle,
        card: CARD,
        ..DeviceInfo::default()
    }
}

fn built_in() -> World {
    let mut speakers = output(0, SPEAKERS, "Built-in Speakers", SPEAKER_PERCENT);
    speakers.ports = vec![
        port(
            "analog-output-speaker",
            "Speakers",
            10000,
            Availability::Unknown,
        ),
        port(
            "analog-output-headphones",
            "Headphones",
            9900,
            Availability::Unplugged,
        ),
    ];
    speakers.active_port = Some("analog-output-speaker".to_owned());
    let mut screen = output(2, SCREEN, "Screen (HDMI)", SCREEN_PERCENT);
    screen.state = RunState::Suspended;
    screen.ports = vec![port(
        "hdmi-output-0",
        "HDMI / DisplayPort",
        5900,
        Availability::Plugged,
    )];
    screen.active_port = Some("hdmi-output-0".to_owned());
    let microphone = DeviceInfo {
        index: 4,
        owner_module: INVALID_INDEX,
        name: MICROPHONE.to_owned(),
        description: "Built-in Microphone".to_owned(),
        sample_spec: stereo(),
        channel_map: vec![1, 2],
        volume: stereo_at(MICROPHONE_PERCENT),
        monitor: INVALID_INDEX,
        driver: Some(ALSA.to_owned()),
        properties: vec![("device.bus".to_owned(), "pci".to_owned())],
        state: RunState::Idle,
        card: CARD,
        ports: vec![
            port(
                "analog-input-internal-mic",
                "Internal Microphone",
                8900,
                Availability::Unknown,
            ),
            port(
                "analog-input-mic",
                "Microphone",
                8700,
                Availability::Unplugged,
            ),
        ],
        active_port: Some("analog-input-internal-mic".to_owned()),
        ..DeviceInfo::default()
    };
    World {
        instance: 1,
        cookie: 1,
        server: Some(ServerInfo {
            package: "PulseAudio (on PipeWire 1.2.7)".to_owned(),
            version: "15.0.0".to_owned(),
            host: "seeddesk".to_owned(),
            sample_spec: stereo(),
            default_sink: Some(SPEAKERS.to_owned()),
            default_source: Some(MICROPHONE.to_owned()),
        }),
        version: seeddesk_sound::protocol::VERSION_LADDER[0],
        inputs: vec![microphone, monitor_of(&speakers), monitor_of(&screen)],
        outputs: vec![speakers, screen],
        playback: Vec::new(),
        recording: Vec::new(),
        cards: vec![CardInfo {
            index: CARD,
            name: "alsa_card.pci-0000_00_1f.3".to_owned(),
            driver: Some(ALSA.to_owned()),
            profiles: vec![
                profile(
                    "output:analog-stereo+output:hdmi-stereo+input:analog-stereo",
                    "Analog Stereo Duplex + Digital Stereo (HDMI) Output",
                    2,
                    1,
                    6565,
                ),
                profile(
                    "output:analog-stereo+input:analog-stereo",
                    "Analog Stereo Duplex",
                    1,
                    1,
                    6500,
                ),
                profile("off", "Off", 0, 0, 0),
            ],
            active_profile: Some(
                "output:analog-stereo+output:hdmi-stereo+input:analog-stereo".to_owned(),
            ),
            properties: vec![
                ("device.description".to_owned(), "Built-in Audio".to_owned()),
                ("device.bus".to_owned(), "pci".to_owned()),
            ],
        }],
        usb_devices: std::collections::BTreeMap::new(),
        unreadable: Vec::new(),
        applied: 0,
    }
}

fn card_name(name: &str) -> String {
    format!("alsa_card.usb-{}-00", identifier(name))
}

fn identifier(name: &str) -> String {
    name.chars()
        .map(|letter| {
            if letter.is_ascii_alphanumeric() {
                letter
            } else {
                '_'
            }
        })
        .collect()
}

/// The card, and the one input on it, a server makes of a USB device: the
/// card states the serial the device's descriptor does, as a real server
/// repeats it, so the page stands the driver's controls beside the input.
fn usb_card(index: u32, name: &str, offered: &Offered) -> (CardInfo, DeviceInfo) {
    let label = offered.device.name.clone();
    let serial = offered
        .device
        .usb
        .as_ref()
        .map(|usb| usb.serial.clone())
        .unwrap_or_default();
    let mut properties = vec![
        ("device.description".to_owned(), label.clone()),
        ("device.bus".to_owned(), "usb".to_owned()),
    ];
    if !serial.is_empty() {
        properties.push(("device.serial".to_owned(), serial));
    }
    let card = CardInfo {
        index,
        name: name.to_owned(),
        driver: Some(ALSA.to_owned()),
        profiles: vec![
            profile("input:mono-fallback", "Mono Input", 0, 1, 100),
            profile("off", "Off", 0, 0, 0),
        ],
        active_profile: Some("input:mono-fallback".to_owned()),
        properties,
    };
    let input = DeviceInfo {
        index,
        owner_module: INVALID_INDEX,
        name: format!(
            "alsa_input.usb-{}-00.mono-fallback",
            identifier(&offered.device.name)
        ),
        description: label,
        sample_spec: mono(),
        channel_map: vec![0],
        volume: vec![seeddesk_sound::protocol::volume_of(100)],
        monitor: INVALID_INDEX,
        driver: Some(ALSA.to_owned()),
        properties: vec![("device.bus".to_owned(), "usb".to_owned())],
        state: RunState::Idle,
        card: index,
        ..DeviceInfo::default()
    };
    (card, input)
}

#[cfg(test)]
#[path = "footage_tests.rs"]
mod tests;
