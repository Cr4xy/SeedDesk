//! Speaks raw PulseAudio native protocol over the user session socket; descriptions grow only at
//! the end, so readers parse versioned prefixes and stop.
//! Multi-entry list replies have no per-item framing, so any parse mismatch steps down
//! `VERSION_LADDER` instead of risking desync.

use super::wire::{
    Payload, Reader, SampleSpec, WireError, WireResult, INVALID_INDEX, NORMAL_VOLUME,
};

/// Protocol version fallback order (best-first): 32 adds port/profile availability, card ports, and
/// recording volume; 23 drops availability and card ports.
/// 15 drops all ports but keeps card association; 13 is the minimum version with property lists
/// (device/app names).
pub const VERSION_LADDER: [u32; 4] = [32, 23, 15, 13];

pub const PROPERTY_LIST_VERSION: u32 = 13;
/// The first version that states the card a device belongs to, its base
/// volume, and whether it is running, idle or suspended.
pub const CARD_VERSION: u32 = 15;
pub const PORT_VERSION: u32 = 16;
pub const CORKED_VERSION: u32 = 19;
/// The first version that says whether one program's playback has a volume of
/// its own and whether it may be set.
pub const STREAM_VOLUME_VERSION: u32 = 20;
pub const RECORDING_VOLUME_VERSION: u32 = 22;
pub const PORT_AVAILABILITY_VERSION: u32 = 24;
/// The first version that states each port's availability group and type.
pub const PORT_GROUP_VERSION: u32 = 34;
/// Protocol versions where sink (21) and source (22) descriptions gain trailing format lists; they
/// differ by 1 with no ladder rung between.
/// Must still parse them in multi-device lists or the next entry starts misaligned by one value.
pub const SINK_FORMATS_VERSION: u32 = 21;
pub const SOURCE_FORMATS_VERSION: u32 = 22;
/// The first version that ends one program's playback with the format it
/// negotiated, and the version whose recording block ends with the same.
pub const PLAYBACK_FORMAT_VERSION: u32 = 21;
/// The first version that states a card's own ports, which sit between the
/// card's profiles and the end of its description.
pub const CARD_PORT_VERSION: u32 = 26;
pub const CARD_PORT_LATENCY_VERSION: u32 = 27;
pub const PROFILE_AVAILABILITY_VERSION: u32 = 29;
/// The version a client playing sound asks for: the one every current library
/// announces, so the shape of what it sends is the shape every server is most
/// used to reading.
pub const PLAYBACK_VERSION: u32 = 35;
/// The first version whose playback streams take the seven flags asking the
/// server to leave their format, rate, channels or sink alone.
pub const STREAM_FLAGS_VERSION: u32 = 12;
/// The first version whose playback streams state whether their volume was
/// set, and whether they ask for data early.
pub const STREAM_VOLUME_SET_VERSION: u32 = 14;
/// The first version whose playback streams state whether their mute was set,
/// and how they stand towards a suspended sink.
pub const STREAM_SUSPEND_VERSION: u32 = 15;
pub const STREAM_RELATIVE_VOLUME_VERSION: u32 = 17;
pub const STREAM_PASSTHROUGH_VERSION: u32 = 18;
pub const STREAM_FORMATS_VERSION: u32 = 21;

/// The length of the authentication cookie every connection states, whatever
/// it holds.
pub const COOKIE_BYTES: usize = 256;

pub const DEFAULT_SINK: &str = "@DEFAULT_SINK@";
pub const DEFAULT_SOURCE: &str = "@DEFAULT_SOURCE@";

/// Buffer attribute sentinel asking the server to choose the size itself.
pub const SERVER_CHOSEN: u32 = u32::MAX;

pub const COMMAND_ERROR: u32 = 0;
pub const COMMAND_REPLY: u32 = 2;
pub const COMMAND_CREATE_PLAYBACK_STREAM: u32 = 3;
pub const COMMAND_DELETE_PLAYBACK_STREAM: u32 = 4;
pub const COMMAND_AUTH: u32 = 8;
pub const COMMAND_SET_CLIENT_NAME: u32 = 9;
pub const COMMAND_DRAIN_PLAYBACK_STREAM: u32 = 12;
pub const COMMAND_GET_PLAYBACK_LATENCY: u32 = 14;
pub const COMMAND_GET_SERVER_INFO: u32 = 20;
pub const COMMAND_GET_SINK_INFO: u32 = 21;
pub const COMMAND_GET_SINK_INFO_LIST: u32 = 22;
pub const COMMAND_GET_SOURCE_INFO: u32 = 23;
pub const COMMAND_GET_SOURCE_INFO_LIST: u32 = 24;
pub const COMMAND_GET_SINK_INPUT_INFO_LIST: u32 = 30;
pub const COMMAND_GET_SOURCE_OUTPUT_INFO_LIST: u32 = 32;
pub const COMMAND_SUBSCRIBE: u32 = 35;
pub const COMMAND_SET_SINK_VOLUME: u32 = 36;
pub const COMMAND_SET_SINK_INPUT_VOLUME: u32 = 37;
pub const COMMAND_SET_SOURCE_VOLUME: u32 = 38;
pub const COMMAND_SET_SINK_MUTE: u32 = 39;
pub const COMMAND_SET_SOURCE_MUTE: u32 = 40;
pub const COMMAND_FLUSH_PLAYBACK_STREAM: u32 = 42;
pub const COMMAND_SET_DEFAULT_SINK: u32 = 44;
pub const COMMAND_SET_DEFAULT_SOURCE: u32 = 45;
pub const COMMAND_KILL_SINK_INPUT: u32 = 49;
pub const COMMAND_KILL_SOURCE_OUTPUT: u32 = 50;
pub const COMMAND_SUBSCRIBE_EVENT: u32 = 66;
pub const COMMAND_MOVE_SINK_INPUT: u32 = 67;
pub const COMMAND_MOVE_SOURCE_OUTPUT: u32 = 68;
pub const COMMAND_SET_SINK_INPUT_MUTE: u32 = 69;
pub const COMMAND_SUSPEND_SINK: u32 = 70;
pub const COMMAND_SUSPEND_SOURCE: u32 = 71;
pub const COMMAND_GET_CARD_INFO_LIST: u32 = 89;
pub const COMMAND_SET_CARD_PROFILE: u32 = 90;
pub const COMMAND_SET_SINK_PORT: u32 = 96;
pub const COMMAND_SET_SOURCE_PORT: u32 = 97;
pub const COMMAND_SET_SOURCE_OUTPUT_VOLUME: u32 = 98;
pub const COMMAND_SET_SOURCE_OUTPUT_MUTE: u32 = 99;

// What the server says to a client playing sound, unasked: how many more
// bytes it wants, and that it ended the stream.
pub const COMMAND_REQUEST: u32 = 61;
pub const COMMAND_PLAYBACK_STREAM_KILLED: u32 = 64;

pub const SAMPLE_FORMAT_S16LE: u8 = 3;
pub const CHANNEL_POSITION_MONO: u8 = 0;
/// The two channel positions a stereo stream states: front left, front right.
pub const CHANNEL_POSITIONS_STEREO: [u8; 2] = [1, 2];

pub const SUBSCRIBE_EVERYTHING: u32 = 0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0080 | 0x0200;

pub const EVENT_FACILITY_MASK: u32 = 0x000f;
pub const EVENT_FACILITY_SINK: u32 = 0;
pub const EVENT_FACILITY_SOURCE: u32 = 1;
pub const EVENT_FACILITY_SINK_INPUT: u32 = 2;
pub const EVENT_FACILITY_SOURCE_OUTPUT: u32 = 3;
pub const EVENT_FACILITY_SERVER: u32 = 7;
pub const EVENT_FACILITY_CARD: u32 = 9;

pub const EVENT_TYPE_MASK: u32 = 0x0030;
pub const EVENT_TYPE_NEW: u32 = 0x0000;
pub const EVENT_TYPE_CHANGE: u32 = 0x0010;
pub const EVENT_TYPE_REMOVE: u32 = 0x0020;

/// Maps PulseAudio error codes a mixer can provoke to user-facing messages; other codes
/// intentionally return a generic refusal.
#[must_use]
pub fn refusal(code: u32) -> &'static str {
    match code {
        1 => "the sound server did not allow this",
        3 => "the sound server did not understand what was asked of it",
        5 => "that device or program is no longer there",
        15 => "that cannot be done to it while it is in this state",
        19 => "this sound server cannot do that",
        23 => "this sound server has not implemented that",
        26 => "the sound server was busy with it",
        _ => "the sound server refused it",
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Availability {
    /// The device cannot tell, which is the ordinary answer for most ports.
    #[default]
    Unknown,
    Unplugged,
    Plugged,
}

impl Availability {
    const fn from_wire(value: u32) -> Self {
        match value {
            1 => Self::Unplugged,
            2 => Self::Plugged,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunState {
    Running,
    Idle,
    Suspended,
    /// The server did not say, which is every server before version 15.
    #[default]
    Unknown,
}

impl RunState {
    const fn from_wire(value: u32) -> Self {
        match value {
            0 => Self::Running,
            1 => Self::Idle,
            2 => Self::Suspended,
            _ => Self::Unknown,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "Playing",
            Self::Idle => "Idle",
            Self::Suspended => "Off",
            Self::Unknown => "",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub name: String,
    pub description: String,
    pub priority: u32,
    pub availability: Availability,
}

/// One sink or one source, which the protocol describes identically.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub index: u32,
    pub owner_module: u32,
    /// The server's own identifier, which is what a command names it by and
    /// what a stream states it is attached to.
    pub name: String,
    /// The label a person reads. A server that gives none leaves this empty
    /// and a window shows the identifier instead.
    pub description: String,
    pub sample_spec: SampleSpec,
    pub channel_map: Vec<u8>,
    /// One volume per channel. A device set with its channels apart is a
    /// balance somebody chose, and every change here keeps it.
    pub volume: Vec<u32>,
    pub muted: bool,
    /// For a sink, the source that hears what it plays; for a source, the sink
    /// it is the monitor of. [`INVALID_INDEX`] where there is none, which is
    /// what tells an ordinary microphone from a monitor.
    pub monitor: u32,
    pub monitor_name: Option<String>,
    pub driver: Option<String>,
    pub flags: u32,
    pub properties: Vec<(String, String)>,
    pub state: RunState,
    /// The card this device belongs to, or [`INVALID_INDEX`] for one that
    /// belongs to no card at all — a null sink, a network stream.
    pub card: u32,
    pub ports: Vec<Port>,
    pub active_port: Option<String>,
}

impl DeviceInfo {
    /// Valid only for sources (inputs); on a sink, `monitor` is its monitor source index.
    #[must_use]
    pub const fn is_monitor(&self) -> bool {
        self.monitor != INVALID_INDEX
    }

    #[must_use]
    pub fn label(&self) -> &str {
        if self.description.is_empty() {
            &self.name
        } else {
            &self.description
        }
    }

    #[must_use]
    pub fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// One program's playback or one program's recording.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamInfo {
    pub index: u32,
    pub owner_module: u32,
    /// What the stream calls itself, which is usually the track or the call.
    pub name: String,
    pub client: u32,
    /// The sink this playback goes to, or the source this recording comes
    /// from.
    pub device: u32,
    pub sample_spec: SampleSpec,
    pub volume: Vec<u32>,
    pub muted: bool,
    pub corked: bool,
    /// Whether the server keeps a volume for this stream at all, and whether
    /// a client may set it. A server too old to say either is taken at its
    /// word that it does.
    pub has_volume: bool,
    pub volume_writable: bool,
    pub properties: Vec<(String, String)>,
}

impl StreamInfo {
    #[must_use]
    pub fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    #[must_use]
    pub fn application(&self) -> &str {
        self.property("application.name")
            .or_else(|| self.property("application.process.binary"))
            .unwrap_or("")
    }
}

/// One way a card can be arranged: which of its sinks and sources exist while
/// it is chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardProfile {
    pub name: String,
    pub description: String,
    pub sinks: u32,
    pub sources: u32,
    pub priority: u32,
    /// Whether the card can be put in this arrangement now. A server too old
    /// to say is taken to mean it can.
    pub available: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardInfo {
    pub index: u32,
    pub name: String,
    pub driver: Option<String>,
    pub profiles: Vec<CardProfile>,
    pub active_profile: Option<String>,
    pub properties: Vec<(String, String)>,
}

impl CardInfo {
    #[must_use]
    pub fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    #[must_use]
    pub fn label(&self) -> &str {
        match self.property("device.description") {
            Some(description) if !description.is_empty() => description,
            _ => &self.name,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerInfo {
    pub package: String,
    pub version: String,
    pub host: String,
    pub sample_spec: SampleSpec,
    pub default_sink: Option<String>,
    pub default_source: Option<String>,
}

pub fn read_sink(reader: &mut Reader<'_>, version: u32) -> WireResult<DeviceInfo> {
    read_device(reader, version, SINK_FORMATS_VERSION)
}

pub fn read_source(reader: &mut Reader<'_>, version: u32) -> WireResult<DeviceInfo> {
    read_device(reader, version, SOURCE_FORMATS_VERSION)
}

/// Reads one sink or one source, which the protocol describes identically
/// apart from the version at which each began stating its formats.
fn read_device(reader: &mut Reader<'_>, version: u32, formats: u32) -> WireResult<DeviceInfo> {
    let mut device = DeviceInfo {
        index: reader.u32()?,
        name: reader.named("device")?,
        description: reader.string()?.unwrap_or_default(),
        sample_spec: reader.sample_spec()?,
        channel_map: reader.channel_map()?,
        ..DeviceInfo::default()
    };
    device.owner_module = reader.u32()?;
    device.volume = reader.cvolume()?;
    device.muted = reader.boolean()?;
    device.monitor = reader.u32()?;
    device.monitor_name = reader.string()?;
    // How far behind the device is, which changes between two frames and is
    // not what a mixer is about.
    reader.usec()?;
    device.driver = reader.string()?;
    device.flags = reader.u32()?;
    device.card = INVALID_INDEX;
    if version >= PROPERTY_LIST_VERSION {
        device.properties = reader.property_list()?;
        // The latency it was configured for, as against the one above.
        reader.usec()?;
    }
    if version >= CARD_VERSION {
        // The volume the device calls its own normal, which a mixer states
        // nothing in terms of.
        reader.volume()?;
        device.state = RunState::from_wire(reader.u32()?);
        // How many steps its own volume control has.
        reader.u32()?;
        device.card = reader.u32()?;
    }
    if version >= PORT_VERSION {
        device.ports = read_ports(reader, version)?;
        device.active_port = reader.string()?;
    }
    if version >= formats {
        // Must consume trailing format_info entries so subsequent devices in a list stay aligned.
        let count = reader.u8()?;
        for _ in 0..count {
            reader.skip_format_info()?;
        }
    }
    Ok(device)
}

fn read_ports(reader: &mut Reader<'_>, version: u32) -> WireResult<Vec<Port>> {
    let count = reader.u32()?;
    let count = usize::try_from(count)
        .map_err(|_| WireError::new("the sound server stated an impossible number of ports"))?;
    let mut ports = Vec::new();
    for _ in 0..count {
        let name = reader.named("port")?;
        let description = reader.string()?.unwrap_or_default();
        let priority = reader.u32()?;
        let availability = if version >= PORT_AVAILABILITY_VERSION {
            Availability::from_wire(reader.u32()?)
        } else {
            Availability::Unknown
        };
        if version >= PORT_GROUP_VERSION {
            reader.string_bytes()?;
            reader.u32()?;
        }
        ports.push(Port {
            name,
            description,
            priority,
            availability,
        });
    }
    Ok(ports)
}

pub fn read_playback(reader: &mut Reader<'_>, version: u32) -> WireResult<StreamInfo> {
    let mut stream = StreamInfo {
        index: reader.u32()?,
        name: reader.string()?.unwrap_or_default(),
        ..StreamInfo::default()
    };
    stream.owner_module = reader.u32()?;
    stream.client = reader.u32()?;
    stream.device = reader.u32()?;
    stream.sample_spec = reader.sample_spec()?;
    reader.channel_map()?;
    stream.volume = reader.cvolume()?;
    // How far behind the stream is, and how far behind the sink it plays
    // through.
    reader.usec()?;
    reader.usec()?;
    // How it is being resampled, and which module implements it.
    reader.string()?;
    reader.string()?;
    // Every server a client will meet states a mute; version 11 is far behind
    // the oldest rung of the ladder.
    stream.muted = reader.boolean()?;
    if version >= PROPERTY_LIST_VERSION {
        stream.properties = reader.property_list()?;
    }
    if version >= CORKED_VERSION {
        stream.corked = reader.boolean()?;
    }
    if version >= STREAM_VOLUME_VERSION {
        stream.has_volume = reader.boolean()?;
        stream.volume_writable = reader.boolean()?;
    } else {
        // A server that does not say has always let a mixer set one.
        stream.has_volume = true;
        stream.volume_writable = true;
    }
    if version >= PLAYBACK_FORMAT_VERSION {
        reader.skip_format_info()?;
    }
    Ok(stream)
}

/// Reads one recording stream (`source-output`).
/// Layout matches playback until the resampler, then diverges: recording volume wasn't added until
/// v22 so volume/mute sit *after* the property list.
pub fn read_recording(reader: &mut Reader<'_>, version: u32) -> WireResult<StreamInfo> {
    let mut stream = StreamInfo {
        index: reader.u32()?,
        name: reader.string()?.unwrap_or_default(),
        ..StreamInfo::default()
    };
    stream.owner_module = reader.u32()?;
    stream.client = reader.u32()?;
    stream.device = reader.u32()?;
    stream.sample_spec = reader.sample_spec()?;
    reader.channel_map()?;
    reader.usec()?;
    reader.usec()?;
    reader.string()?;
    reader.string()?;
    if version >= PROPERTY_LIST_VERSION {
        stream.properties = reader.property_list()?;
    }
    if version >= CORKED_VERSION {
        stream.corked = reader.boolean()?;
    }
    if version >= RECORDING_VOLUME_VERSION {
        stream.volume = reader.cvolume()?;
        stream.muted = reader.boolean()?;
        // Only `has_volume && volume_writable` is ever checked, so the pair is read together as a
        // single adjustability check.
        stream.has_volume = reader.boolean()?;
        stream.volume_writable = reader.boolean()?;
        reader.skip_format_info()?;
    }
    Ok(stream)
}

/// Reads one card description.
/// Unlike most readers, this consumes through the trailing ports because card list replies pack
/// entries back-to-back with no framing.
pub fn read_card(reader: &mut Reader<'_>, version: u32) -> WireResult<CardInfo> {
    let mut card = CardInfo {
        index: reader.u32()?,
        name: reader.named("card")?,
        ..CardInfo::default()
    };
    reader.u32()?;
    card.driver = reader.string()?;
    let profiles = reader.u32()?;
    let profiles = usize::try_from(profiles)
        .map_err(|_| WireError::new("the sound server stated an impossible number of profiles"))?;
    for _ in 0..profiles {
        let name = reader.named("card profile")?;
        let description = reader.string()?.unwrap_or_default();
        let sinks = reader.u32()?;
        let sources = reader.u32()?;
        let priority = reader.u32()?;
        let available = if version >= PROFILE_AVAILABILITY_VERSION {
            reader.u32()? != 0
        } else {
            true
        };
        card.profiles.push(CardProfile {
            name,
            description,
            sinks,
            sources,
            priority,
            available,
        });
    }
    card.active_profile = reader.string()?;
    card.properties = reader.property_list()?;
    if version >= CARD_PORT_VERSION {
        skip_card_ports(reader, version)?;
    }
    Ok(card)
}

/// Consumes trailing card ports (not shown by the mixer, which exposes ports per device) so the
/// next card in a list stays aligned.
fn skip_card_ports(reader: &mut Reader<'_>, version: u32) -> WireResult<()> {
    let count = reader.u32()?;
    let count = usize::try_from(count).map_err(|_| {
        WireError::new("the sound server stated an impossible number of card ports")
    })?;
    for _ in 0..count {
        reader.string()?;
        reader.string()?;
        reader.u32()?;
        reader.u32()?;
        reader.u8()?;
        reader.property_list()?;
        let profiles = reader.u32()?;
        let profiles = usize::try_from(profiles).map_err(|_| {
            WireError::new("the sound server stated an impossible number of port profiles")
        })?;
        for _ in 0..profiles {
            reader.string()?;
        }
        if version >= CARD_PORT_LATENCY_VERSION {
            // The latency offset, which is a signed value under its own tag.
            reader.skip_value()?;
        }
    }
    Ok(())
}

pub fn read_server(reader: &mut Reader<'_>) -> WireResult<ServerInfo> {
    let package = reader.string()?.unwrap_or_default();
    let version = reader.string()?.unwrap_or_default();
    // The user it runs as, which a window never shows: it is the person
    // reading it.
    reader.string()?;
    let host = reader.string()?.unwrap_or_default();
    let sample_spec = reader.sample_spec()?;
    let default_sink = reader.string()?;
    let default_source = reader.string()?;
    Ok(ServerInfo {
        package,
        version,
        host,
        sample_spec,
        default_sink,
        default_source,
    })
}

/// Reads a whole list, which is one description straight after another until
/// the reply runs out.
pub fn read_list<T>(
    payload: &[u8],
    version: u32,
    mut one: impl FnMut(&mut Reader<'_>, u32) -> WireResult<T>,
) -> WireResult<Vec<T>> {
    let mut reader = Reader::over(payload);
    let mut entries = Vec::new();
    while !reader.is_finished() {
        entries.push(one(&mut reader, version)?);
    }
    Ok(entries)
}

#[must_use]
pub fn percent_of(volume: u32) -> u32 {
    let normal = u64::from(NORMAL_VOLUME);
    let percent = (u64::from(volume) * 100 + normal / 2) / normal;
    u32::try_from(percent).unwrap_or(u32::MAX)
}

#[must_use]
pub fn volume_of(percent: u32) -> u32 {
    let volume = u64::from(percent) * u64::from(NORMAL_VOLUME) / 100;
    u32::try_from(volume).unwrap_or(u32::MAX)
}

/// The volume of the loudest channel, which is what a device is said to be at.
#[must_use]
pub fn peak(channels: &[u32]) -> u32 {
    channels.iter().copied().max().unwrap_or(0)
}

/// Scales all channels by the loudest channel's ratio to `percent` so L/R balance is preserved.
/// If all channels are 0 (no ratio exists), sets them uniformly to the target volume so silence can
/// be recovered from.
#[must_use]
pub fn channels_at(channels: &[u32], percent: u32) -> Vec<u32> {
    let target = volume_of(percent);
    let loudest = peak(channels);
    if channels.is_empty() {
        return vec![target];
    }
    if loudest == 0 {
        return vec![target; channels.len()];
    }
    channels
        .iter()
        .map(|channel| {
            let scaled = u64::from(*channel) * u64::from(target) / u64::from(loudest);
            u32::try_from(scaled).unwrap_or(u32::MAX)
        })
        .collect()
}

#[must_use]
pub fn channel_name(position: u8) -> &'static str {
    match position {
        0 => "Mono",
        1 => "Front left",
        2 => "Front right",
        3 => "Front centre",
        4 => "Rear centre",
        5 => "Rear left",
        6 => "Rear right",
        7 => "Subwoofer",
        8 => "Front left of centre",
        9 => "Front right of centre",
        10 => "Side left",
        11 => "Side right",
        44 => "Top centre",
        _ => "Channel",
    }
}

#[must_use]
pub fn sample_format_name(format: u8) -> &'static str {
    match format {
        0 => "8-bit",
        1 => "A-law",
        2 => "µ-law",
        3 | 4 => "16-bit",
        5 | 6 => "32-bit float",
        7 | 8 => "32-bit",
        9 | 10 => "24-bit",
        11 | 12 => "24-bit in 32",
        _ => "",
    }
}

#[must_use]
pub fn by_index(index: u32) -> Payload {
    let mut payload = Payload::new();
    payload.u32(index);
    payload
}

/// The same, for the commands that state a name beside the index. Exactly one
/// of the two may be given, and a mixer always gives the index: an index
/// still names the same device after somebody renames it.
#[must_use]
pub fn by_index_and_no_name(index: u32) -> Payload {
    let mut payload = Payload::new();
    payload.u32(index);
    payload.no_string();
    payload
}

#[must_use]
pub fn by_name(name: &str) -> Payload {
    let mut payload = Payload::new();
    payload.u32(INVALID_INDEX);
    payload.string(name);
    payload
}

#[cfg(test)]
mod tests {
    use super::{
        channel_name, channels_at, peak, percent_of, read_card, read_list, read_playback,
        read_recording, read_server, read_sink, refusal, volume_of, Availability, RunState,
        CARD_VERSION, PROPERTY_LIST_VERSION, VERSION_LADDER,
    };
    use crate::sound::wire::{Payload, Reader, SampleSpec, INVALID_INDEX, NORMAL_VOLUME};

    /// Exactly what a running PulseAudio 16.1 answered a request for one sink
    /// with, captured off the socket: a two-channel null sink at full volume,
    /// unmuted, with its own monitor source behind it.
    const REAL_SINK_PREFIX: &[u8] = &[
        b'L', 0x00, 0x00, 0x00, 0x00, // index 0
        b't', b'p', b'r', b'o', b'b', b'e', 0x00, // name
        b't', b'N', b'u', b'l', b'l', 0x00, // description
        b'a', 0x03, 0x02, 0x00, 0x00, 0xac, 0x44, // s16le, 2 channels, 44100 Hz
        b'm', 0x02, 0x01, 0x02, // front left, front right
        b'L', 0xff, 0xff, 0xff, 0xff, // owning module
        b'v', 0x02, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, // both at 65536
        b'0', // not muted
        b'L', 0x00, 0x00, 0x00, 0x00, // monitor source index
        b't', b'p', b'r', b'o', b'b', b'e', b'.', b'm', b'o', b'n', 0x00, // monitor name
        b'U', 0, 0, 0, 0, 0, 0, 0, 0, // latency
        b't', b'n', b'u', b'l', b'l', 0x00, // driver
        b'L', 0x00, 0x00, 0x00, 0x15, // flags
    ];

    fn with_property_list(prefix: &[u8]) -> Vec<u8> {
        let mut bytes = prefix.to_vec();
        let mut tail = Payload::new();
        tail.open_property_list();
        tail.property("device.description", "Null");
        tail.close_property_list();
        bytes.extend_from_slice(tail.bytes());
        let mut latency = Payload::new();
        latency.byte(b'U');
        bytes.extend_from_slice(latency.bytes());
        bytes.extend_from_slice(&0u64.to_be_bytes());
        bytes
    }

    #[test]
    fn a_real_answer_reads_as_the_sink_it_describes() {
        let bytes = with_property_list(REAL_SINK_PREFIX);
        let mut reader = Reader::over(&bytes);
        let sink = read_sink(&mut reader, PROPERTY_LIST_VERSION).expect("a real answer parses");
        assert_eq!(sink.index, 0);
        assert_eq!(sink.name, "probe");
        assert_eq!(sink.description, "Null");
        assert_eq!(sink.sample_spec.rate, 44100);
        assert_eq!(sink.channel_map, vec![1, 2]);
        assert_eq!(sink.volume, vec![NORMAL_VOLUME, NORMAL_VOLUME]);
        assert!(!sink.muted);
        assert_eq!(sink.monitor_name.as_deref(), Some("probe.mon"));
        assert_eq!(sink.property("device.description"), Some("Null"));
        assert_eq!(sink.monitor, 0, "a sink names the monitor source behind it");
        assert!(reader.is_finished());
    }

    /// One format a device says it will accept: the tag, an encoding under
    /// its own byte tag, and the properties describing it.
    fn one_format(payload: &mut Payload) {
        payload.byte(b'f');
        payload.byte(b'B');
        payload.byte(1);
        payload.open_property_list();
        payload.property("format.sample_format", "\"s16le\"");
        payload.close_property_list();
    }

    fn version_32_sink(ports: &[(&str, u32)], active: Option<&str>) -> Vec<u8> {
        let mut bytes = with_property_list(REAL_SINK_PREFIX);
        let mut tail = Payload::new();
        tail.byte(b'V');
        bytes.extend_from_slice(tail.bytes());
        bytes.extend_from_slice(&NORMAL_VOLUME.to_be_bytes());
        let mut tail = Payload::new();
        tail.u32(2); // suspended
        tail.u32(65537); // volume steps
        tail.u32(4); // card
        tail.u32(u32::try_from(ports.len()).expect("a handful of ports"));
        for (name, availability) in ports {
            tail.string(name);
            tail.string("Speakers");
            tail.u32(100);
            tail.u32(*availability);
        }
        match active {
            Some(port) => tail.string(port),
            None => tail.no_string(),
        }
        tail.byte(b'B');
        tail.byte(2);
        one_format(&mut tail);
        one_format(&mut tail);
        bytes.extend_from_slice(tail.bytes());
        bytes
    }

    #[test]
    fn a_version_32_answer_states_the_card_the_state_and_the_ports() {
        let bytes = version_32_sink(&[("analog-out", 2), ("hdmi-out", 1)], Some("analog-out"));
        let mut reader = Reader::over(&bytes);
        let sink = read_sink(&mut reader, VERSION_LADDER[0]).expect("a version 32 answer parses");
        assert_eq!(sink.state, RunState::Suspended);
        assert_eq!(sink.card, 4);
        assert_eq!(sink.ports.len(), 2);
        assert_eq!(sink.ports[0].name, "analog-out");
        assert_eq!(sink.ports[0].availability, Availability::Plugged);
        assert_eq!(sink.ports[1].availability, Availability::Unplugged);
        assert_eq!(sink.active_port.as_deref(), Some("analog-out"));
        assert!(
            reader.is_finished(),
            "the formats behind the ports are stepped over, so the next device starts where they end"
        );
    }

    #[test]
    fn a_server_that_states_no_ports_leaves_the_device_with_none() {
        let mut bytes = with_property_list(REAL_SINK_PREFIX);
        let mut tail = Payload::new();
        tail.byte(b'V');
        bytes.extend_from_slice(tail.bytes());
        bytes.extend_from_slice(&NORMAL_VOLUME.to_be_bytes());
        let mut tail = Payload::new();
        tail.u32(0);
        tail.u32(65537);
        tail.u32(INVALID_INDEX);
        bytes.extend_from_slice(tail.bytes());

        let mut reader = Reader::over(&bytes);
        let sink = read_sink(&mut reader, CARD_VERSION).expect("a version 15 answer parses");
        assert_eq!(sink.state, RunState::Running);
        assert_eq!(sink.card, INVALID_INDEX);
        assert!(sink.ports.is_empty());
        assert_eq!(sink.active_port, None);
        assert!(reader.is_finished());
    }

    #[test]
    fn a_list_is_one_description_straight_after_another() {
        let mut bytes = version_32_sink(&[], None);
        bytes.extend_from_slice(&version_32_sink(&[], None));
        let sinks = read_list(&bytes, VERSION_LADDER[0], read_sink).expect("two sinks");
        assert_eq!(sinks.len(), 2);
        assert!(read_list(&bytes[..bytes.len() - 3], VERSION_LADDER[0], read_sink).is_err());
    }

    fn playback(version: u32) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.u32(7);
        payload.string("Ein Lied");
        payload.u32(INVALID_INDEX);
        payload.u32(3);
        payload.u32(1);
        payload.byte(b'a');
        payload.byte(5);
        payload.byte(2);
        let mut bytes = payload.bytes().to_vec();
        bytes.extend_from_slice(&48000u32.to_be_bytes());
        let mut tail = Payload::new();
        tail.byte(b'm');
        tail.byte(2);
        tail.byte(1);
        tail.byte(2);
        tail.cvolume(&[32768, 65536]);
        tail.byte(b'U');
        bytes.extend_from_slice(tail.bytes());
        bytes.extend_from_slice(&0u64.to_be_bytes());
        let mut tail = Payload::new();
        tail.byte(b'U');
        bytes.extend_from_slice(tail.bytes());
        bytes.extend_from_slice(&0u64.to_be_bytes());
        let mut tail = Payload::new();
        tail.string("copy");
        tail.string("protocol-native.c");
        tail.boolean(true);
        if version >= PROPERTY_LIST_VERSION {
            tail.open_property_list();
            tail.property("application.name", "Firefox");
            tail.close_property_list();
        }
        if version >= super::CORKED_VERSION {
            tail.boolean(false);
        }
        if version >= super::STREAM_VOLUME_VERSION {
            tail.boolean(true);
            tail.boolean(true);
        }
        if version >= super::PLAYBACK_FORMAT_VERSION {
            one_format(&mut tail);
        }
        bytes.extend_from_slice(tail.bytes());
        bytes
    }

    #[test]
    fn a_playback_names_the_program_and_the_sink_it_goes_to() {
        let bytes = playback(VERSION_LADDER[0]);
        let mut reader = Reader::over(&bytes);
        let stream = read_playback(&mut reader, VERSION_LADDER[0]).expect("a playback parses");
        assert_eq!(stream.index, 7);
        assert_eq!(stream.name, "Ein Lied");
        assert_eq!(stream.device, 1);
        assert_eq!(stream.application(), "Firefox");
        assert_eq!(stream.volume, vec![32768, 65536]);
        assert!(stream.muted);
        assert!(!stream.corked);
        assert!(stream.has_volume && stream.volume_writable);
        assert!(reader.is_finished());
    }

    #[test]
    fn a_server_too_old_to_state_a_stream_volume_is_taken_to_allow_one() {
        let bytes = playback(PROPERTY_LIST_VERSION);
        let mut reader = Reader::over(&bytes);
        let stream = read_playback(&mut reader, PROPERTY_LIST_VERSION).expect("a playback parses");
        assert!(stream.has_volume && stream.volume_writable);
        assert!(!stream.corked);
        assert!(reader.is_finished());
    }

    fn recording(version: u32) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.u32(2);
        payload.string("Anruf");
        payload.u32(INVALID_INDEX);
        payload.u32(4);
        payload.u32(0);
        payload.byte(b'a');
        payload.byte(3);
        payload.byte(1);
        let mut bytes = payload.bytes().to_vec();
        bytes.extend_from_slice(&16000u32.to_be_bytes());
        let mut tail = Payload::new();
        tail.byte(b'm');
        tail.byte(1);
        tail.byte(0);
        tail.byte(b'U');
        bytes.extend_from_slice(tail.bytes());
        bytes.extend_from_slice(&0u64.to_be_bytes());
        let mut tail = Payload::new();
        tail.byte(b'U');
        bytes.extend_from_slice(tail.bytes());
        bytes.extend_from_slice(&0u64.to_be_bytes());
        let mut tail = Payload::new();
        tail.string("copy");
        tail.string("protocol-native.c");
        tail.open_property_list();
        tail.property("application.name", "Telefon");
        tail.close_property_list();
        tail.boolean(true);
        if version >= super::RECORDING_VOLUME_VERSION {
            tail.cvolume(&[49152]);
            tail.boolean(false);
            tail.boolean(true);
            tail.boolean(true);
            one_format(&mut tail);
        }
        bytes.extend_from_slice(tail.bytes());
        bytes
    }

    #[test]
    fn a_recording_states_its_volume_after_its_properties() {
        let bytes = recording(VERSION_LADDER[0]);
        let mut reader = Reader::over(&bytes);
        let stream = read_recording(&mut reader, VERSION_LADDER[0]).expect("a recording parses");
        assert_eq!(stream.index, 2);
        assert_eq!(stream.device, 0);
        assert_eq!(stream.application(), "Telefon");
        assert!(stream.corked, "a paused recording says so");
        assert_eq!(stream.volume, vec![49152]);
        assert!(!stream.muted);
        assert!(stream.has_volume);
        assert!(reader.is_finished());

        let older = recording(super::CORKED_VERSION);
        let mut reader = Reader::over(&older);
        let stream = read_recording(&mut reader, super::CORKED_VERSION).expect("a recording");
        assert!(stream.volume.is_empty(), "a version 19 server states none");
        assert!(!stream.has_volume);
        assert!(reader.is_finished());
    }

    fn card(version: u32, ports: usize) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.u32(4);
        payload.string("alsa_card.pci-0000_00_1f.3");
        payload.u32(1);
        payload.string("module-alsa-card.c");
        payload.u32(2);
        for (name, description) in [
            ("output:analog-stereo", "Analogue Stereo Output"),
            ("off", "Off"),
        ] {
            payload.string(name);
            payload.string(description);
            payload.u32(1);
            payload.u32(0);
            payload.u32(6500);
            if version >= super::PROFILE_AVAILABILITY_VERSION {
                payload.u32(1);
            }
        }
        payload.string("output:analog-stereo");
        payload.open_property_list();
        payload.property("device.description", "Built-in Audio");
        payload.close_property_list();
        if version >= super::CARD_PORT_VERSION {
            payload.u32(u32::try_from(ports).expect("a handful of ports"));
            let mut bytes = payload.bytes().to_vec();
            for _ in 0..ports {
                let mut port = Payload::new();
                port.string("analog-output-speaker");
                port.string("Speakers");
                port.u32(10000);
                port.u32(2);
                port.byte(b'B');
                port.byte(1);
                port.open_property_list();
                port.close_property_list();
                port.u32(1);
                port.string("output:analog-stereo");
                bytes.extend_from_slice(port.bytes());
                if version >= super::CARD_PORT_LATENCY_VERSION {
                    bytes.push(b'r');
                    bytes.extend_from_slice(&0i64.to_be_bytes());
                }
            }
            return bytes;
        }
        payload.bytes().to_vec()
    }

    #[test]
    fn a_card_states_its_profiles_and_the_one_it_is_in() {
        let bytes = card(VERSION_LADDER[0], 2);
        let mut reader = Reader::over(&bytes);
        let card = read_card(&mut reader, VERSION_LADDER[0]).expect("a card parses");
        assert_eq!(card.index, 4);
        assert_eq!(card.label(), "Built-in Audio");
        assert_eq!(card.profiles.len(), 2);
        assert_eq!(card.profiles[1].name, "off");
        assert!(card.profiles[0].available);
        assert_eq!(card.active_profile.as_deref(), Some("output:analog-stereo"));
        assert!(
            reader.is_finished(),
            "a card's own ports are stepped over so the next card starts where they end"
        );
    }

    #[test]
    fn two_cards_in_one_answer_are_told_apart_by_stepping_over_the_first() {
        let mut bytes = card(VERSION_LADDER[0], 3);
        bytes.extend_from_slice(&card(VERSION_LADDER[0], 0));
        let cards = read_list(&bytes, VERSION_LADDER[0], read_card).expect("two cards");
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[1].profiles.len(), 2);
    }

    #[test]
    fn an_older_card_answer_has_no_ports_to_step_over() {
        let bytes = card(super::CARD_VERSION, 0);
        let mut reader = Reader::over(&bytes);
        let card = read_card(&mut reader, super::CARD_VERSION).expect("a card parses");
        assert_eq!(card.profiles.len(), 2);
        assert!(card.profiles.iter().all(|profile| profile.available));
        assert!(reader.is_finished());
    }

    #[test]
    fn the_server_names_the_devices_it_calls_default() {
        let mut payload = Payload::new();
        payload.string("pulseaudio");
        payload.string("16.1");
        payload.string("seeddesk");
        payload.string("seedhost");
        payload.byte(b'a');
        payload.byte(3);
        payload.byte(2);
        let mut bytes = payload.bytes().to_vec();
        bytes.extend_from_slice(&44100u32.to_be_bytes());
        let mut tail = Payload::new();
        tail.string("probe_out");
        tail.no_string();
        bytes.extend_from_slice(tail.bytes());

        let mut reader = Reader::over(&bytes);
        let server = read_server(&mut reader).expect("a server description");
        assert_eq!(server.package, "pulseaudio");
        assert_eq!(server.version, "16.1");
        assert_eq!(server.host, "seedhost");
        assert_eq!(
            server.sample_spec,
            SampleSpec {
                format: 3,
                channels: 2,
                rate: 44100
            }
        );
        assert_eq!(server.default_sink.as_deref(), Some("probe_out"));
        assert_eq!(server.default_source, None);
    }

    #[test]
    fn a_volume_and_a_percentage_are_the_same_reading() {
        assert_eq!(percent_of(NORMAL_VOLUME), 100);
        assert_eq!(percent_of(0), 0);
        assert_eq!(percent_of(NORMAL_VOLUME / 2), 50);
        assert_eq!(volume_of(100), NORMAL_VOLUME);
        assert_eq!(volume_of(0), 0);
        assert_eq!(percent_of(volume_of(37)), 37);
        assert_eq!(percent_of(volume_of(150)), 150);
    }

    #[test]
    fn a_balance_survives_a_change_of_volume() {
        let half_left = vec![65536, 32768];
        let quieter = channels_at(&half_left, 50);
        assert_eq!(peak(&quieter), volume_of(50));
        assert_eq!(quieter[1] * 2, quieter[0], "the balance is kept");

        let silent = channels_at(&[0, 0], 40);
        assert_eq!(silent, vec![volume_of(40); 2], "silence keeps no balance");
        assert_eq!(channels_at(&[], 40), vec![volume_of(40)]);
    }

    #[test]
    fn the_ladder_only_ever_states_less() {
        assert!(VERSION_LADDER.windows(2).all(|pair| pair[0] > pair[1]));
        assert_eq!(
            *VERSION_LADDER.last().expect("a rung"),
            PROPERTY_LIST_VERSION
        );
    }

    #[test]
    fn a_refusal_is_stated_in_words_a_person_can_act_on() {
        for code in [1, 3, 5, 15, 19, 23, 26, 999] {
            let stated = refusal(code);
            assert!(!stated.is_empty());
            assert!(
                stated.chars().next().is_some_and(char::is_lowercase),
                "a refusal finishes somebody else's sentence: {stated}"
            );
        }
    }

    #[test]
    fn a_channel_position_is_named_where_a_person_would_recognize_it() {
        assert_eq!(channel_name(1), "Front left");
        assert_eq!(channel_name(2), "Front right");
        assert_eq!(channel_name(7), "Subwoofer");
        assert_eq!(channel_name(200), "Channel");
    }

    #[test]
    fn port_group_fields_and_by_name_payloads_match_protocol() {
        let mut bytes = with_property_list(REAL_SINK_PREFIX);
        let mut payload = Payload::new();
        payload.byte(b'V');
        payload.raw(&NORMAL_VOLUME.to_be_bytes());
        payload.u32(0);
        payload.u32(65537);
        payload.u32(1);
        payload.u32(1);
        payload.string("analog-output-headphones");
        payload.string("Headphones");
        payload.u32(9000);
        payload.u32(2);
        payload.string("Headphones");
        payload.u32(3);
        payload.string("analog-output-headphones");
        payload.u8(0);
        bytes.extend_from_slice(payload.bytes());
        let mut reader = Reader::over(&bytes);
        let sink = read_sink(&mut reader, super::PLAYBACK_VERSION).unwrap();
        assert!(reader.is_finished());
        assert_eq!(sink.ports.len(), 1);
        assert_eq!(sink.ports[0].name, "analog-output-headphones");
        assert_eq!(sink.ports[0].availability, Availability::Plugged);
        assert_eq!(
            sink.active_port.as_deref(),
            Some("analog-output-headphones")
        );

        let named = super::by_name(super::DEFAULT_SINK);
        let mut reader = Reader::over(named.bytes());
        assert_eq!(reader.u32().unwrap(), INVALID_INDEX);
        assert_eq!(
            reader.string().unwrap().as_deref(),
            Some(super::DEFAULT_SINK)
        );
        assert!(reader.is_finished());
    }
}
