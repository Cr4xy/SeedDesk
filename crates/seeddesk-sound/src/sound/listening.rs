//! Deliberate listening changes using existing sound-server mixing. Mono is
//! a server-owned remap output discoverable after Settings closes; stereo
//! restores current routes and retires that processing node.
use super::{
    diagnostics::{server_cookie, stale, Device},
    protocol::{self, DeviceInfo, ServerInfo, StreamInfo},
    wire::{Payload, Reader, INVALID_INDEX},
    Command, Connection, DeviceKind, StreamKind,
};
use std::{io, time::Instant};
const LOAD_MODULE: u32 = 51;
const UNLOAD_MODULE: u32 = 52;
pub const OWNER: &str = "seeddesk.mono.owner";
pub const MASTER: &str = "seeddesk.mono.master";
pub const OWNER_VALUE: &str = "seeddesk-v1";
pub const DESCRIPTION: &str = "Mono listening";

#[must_use]
pub fn sink_name(master: &DeviceInfo) -> String {
    format!("seeddesk_mono_{}", master.index)
}

fn unavailable(
    stage: &'static str,
    module: Option<u32>,
    outputs: &[DeviceInfo],
    master: &str,
) -> io::Error {
    // Keep the person's stale-device message while retaining the native
    // refusal in Debug/error reports. No device names or descriptions leave
    // the connection: only module identities and metadata matches are kept.
    struct Unavailable(String);
    impl std::fmt::Debug for Unavailable {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter
                .debug_tuple("MonoUnavailable")
                .field(&self.0)
                .finish()
        }
    }
    impl std::fmt::Display for Unavailable {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            std::fmt::Display::fmt(&stale(), formatter)
        }
    }
    impl std::error::Error for Unavailable {}
    let ownership = outputs
        .iter()
        .take(8)
        .map(|output| {
            (
                output.owner_module,
                output.property(OWNER) == Some(OWNER_VALUE),
                output.property(MASTER) == Some(master),
            )
        })
        .collect::<Vec<_>>();
    io::Error::new(
        io::ErrorKind::NotFound,
        Unavailable(format!(
            "{stage}; module={module:?}; outputs={}; first_ownership={ownership:?}",
            outputs.len()
        )),
    )
}

pub fn mono_output<'a>(outputs: &'a [DeviceInfo], master: &str) -> Option<&'a DeviceInfo> {
    outputs.iter().find(|d| {
        d.property(OWNER) == Some(OWNER_VALUE)
            && d.property(MASTER) == Some(master)
            && d.owner_module != INVALID_INDEX
    })
}
/// Change one reported channel, preserving all other gains. No remix or DSP.
pub fn channel_gain(device: &DeviceInfo, position: u8, volume: u32) -> io::Result<Vec<u32>> {
    if device.channel_map.len() != device.volume.len() {
        return Err(stale());
    }
    let at = device
        .channel_map
        .iter()
        .position(|p| *p == position)
        .ok_or_else(stale)?;
    let mut channels = device.volume.clone();
    channels[at] = volume;
    Ok(channels)
}
/// Runs on a worker. One joined connection fences this whole transaction;
/// output identity is validated again before enabling. No reconnect occurs.
pub fn set_mono(connection: &mut Connection, target: &Device, enabled: bool) -> io::Result<()> {
    if server_cookie(connection)? != target.cookie {
        return Err(unavailable(
            "server identity changed",
            None,
            &[],
            &target.name,
        ));
    }
    let previous = connection.subscription_mask();
    let outputs = 1 << protocol::EVENT_FACILITY_SINK;
    let borrowed = enabled && previous & outputs == 0;
    if borrowed {
        connection.set_subscription_mask(previous | outputs)?;
    }
    let result = change_mono(connection, target, enabled);
    let restored = if borrowed {
        connection.set_subscription_mask(previous)
    } else {
        Ok(())
    };
    result.and(restored)
}

fn change_mono(connection: &mut Connection, target: &Device, enabled: bool) -> io::Result<()> {
    let mut mixer = Native {
        connection,
        publication_deadline: None,
    };
    change_mono_with(&mut mixer, target.index, &target.name, enabled)
}

pub fn change_mono_with(
    mixer: &mut impl Mixer,
    index: u32,
    name: &str,
    enabled: bool,
) -> io::Result<()> {
    let all = mixer.outputs()?;
    let master = all.iter().find(|d| d.index == index && d.name == name);
    // A remaining virtual row can retire its processing even after its
    // physical master disappeared. Metadata never authorizes another module.
    if !enabled {
        if let Some(name) = master.and_then(|d| {
            d.property(MASTER)
                .filter(|_| d.property(OWNER) == Some(OWNER_VALUE))
        }) {
            let physical = all.iter().find(|d| d.name == name);
            return disable(mixer, name, physical);
        }
    }
    if enabled {
        enable(
            mixer,
            master.ok_or_else(|| unavailable("master output absent", None, &all, name))?,
        )
    } else {
        disable(mixer, name, master)
    }
}

pub trait Mixer {
    fn outputs(&mut self) -> io::Result<Vec<DeviceInfo>>;
    fn playback(&mut self) -> io::Result<Vec<StreamInfo>>;
    fn server(&mut self) -> io::Result<ServerInfo>;
    fn change(&mut self, command: Command) -> io::Result<()>;
    /// Loads `module-remap-sink` folding `master` into one channel, as
    /// [`sink_name`], [`DESCRIPTION`], [`OWNER`] and [`MASTER`] describe its
    /// output, and answers the module's number.
    fn load(&mut self, master: &DeviceInfo) -> io::Result<u32>;
    fn unload(&mut self, module: u32) -> io::Result<()>;
    /// Returns once the server's outputs changed, after a load whose output
    /// was not published yet.
    fn wait_for_output_change(&mut self) -> io::Result<()>;
}

fn published_outputs(
    mixer: &mut impl Mixer,
    master: &DeviceInfo,
    module: u32,
) -> io::Result<Vec<DeviceInfo>> {
    loop {
        let all = mixer.outputs()?;
        if !all
            .iter()
            .any(|output| output.index == master.index && output.name == master.name)
        {
            return Err(unavailable(
                "master changed during mono publication",
                Some(module),
                &all,
                &master.name,
            ));
        }
        if mono_output(&all, &master.name).is_some() {
            return Ok(all);
        }
        // Module-load acceptance can precede publication of its output.
        // Observe a provider change, never a guessed delay or a fixed retry count.
        mixer.wait_for_output_change()?;
    }
}
fn enable(mixer: &mut impl Mixer, master: &DeviceInfo) -> io::Result<()> {
    if mono_output(&mixer.outputs()?, &master.name).is_some() {
        return Ok(());
    }
    if master.channel_map.len() != 2
        || !master.channel_map.contains(&1)
        || !master.channel_map.contains(&2)
        || master.property(OWNER).is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Mono listening needs an available stereo output.",
        ));
    }
    let module = mixer.load(master)?;
    if module == INVALID_INDEX {
        return Err(unavailable(
            "invalid module receipt",
            Some(module),
            &[],
            &master.name,
        ));
    }
    let result = (|| {
        let all = published_outputs(mixer, master, module)?;
        let mono = mono_output(&all, &master.name).ok_or_else(|| {
            unavailable(
                "mono output metadata absent",
                Some(module),
                &all,
                &master.name,
            )
        })?;
        if mono.owner_module != module {
            return Err(unavailable(
                "mono output belongs to another module",
                Some(module),
                &all,
                &master.name,
            ));
        }
        if mixer.server()?.default_sink.as_deref() == Some(&master.name) {
            mixer.change(Command::MakeDefault {
                kind: DeviceKind::Output,
                name: mono.name.clone(),
            })?;
        }
        // Query after changing default so arrivals during setup are covered.
        for stream in mixer.playback()? {
            if stream.device == master.index && stream.owner_module != module {
                move_stream(mixer, stream.index, mono.index)?;
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        // Roll back routes where possible, then always retire the exact module
        // returned on this same connection, even if metadata was unreadable.
        let restored = restore(mixer, &master.name, Some(master), module);
        let retired = mixer.unload(module);
        if restored.is_err() || retired.is_err() {
            return Err(io::Error::other(format!("Mono listening could not be enabled: {error}. Its output could not be restored; choose Stereo again.")));
        }
        return Err(error);
    }
    Ok(())
}
fn disable(mixer: &mut impl Mixer, name: &str, master: Option<&DeviceInfo>) -> io::Result<()> {
    let all = mixer.outputs()?;
    let Some(mono) = mono_output(&all, name) else {
        return Ok(());
    };
    let restored = restore(mixer, name, master, mono.owner_module);
    let retired = mixer.unload(mono.owner_module);
    restored.and(retired)
}
fn restore(
    mixer: &mut impl Mixer,
    name: &str,
    master: Option<&DeviceInfo>,
    module: u32,
) -> io::Result<()> {
    let all = mixer.outputs()?;
    let Some(mono) = mono_output(&all, name).filter(|d| d.owner_module == module) else {
        return Ok(());
    };
    let Some(master) = master.filter(|master| {
        all.iter()
            .any(|output| output.index == master.index && output.name == master.name)
    }) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The original output disconnected. Choose an available output.",
        ));
    };
    if mixer.server()?.default_sink.as_deref() == Some(&mono.name) {
        mixer.change(Command::MakeDefault {
            kind: DeviceKind::Output,
            name: master.name.clone(),
        })?;
    }
    for stream in mixer.playback()? {
        // Preserve later deliberate moves elsewhere. New streams on mono
        // return to its master along with streams present at enable time.
        if stream.device == mono.index {
            move_stream(mixer, stream.index, master.index)?;
        }
    }
    Ok(())
}
/// Move one program's sound to another output. One that ended meanwhile needs
/// no moving.
fn move_stream(mixer: &mut impl Mixer, index: u32, device: u32) -> io::Result<()> {
    let moved = mixer.change(Command::MoveStream {
        kind: StreamKind::Playback,
        index,
        device,
    });
    match moved {
        Err(_) if !mixer.playback()?.iter().any(|stream| stream.index == index) => Ok(()),
        moved => moved,
    }
}
fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}
fn module_arguments(master: &DeviceInfo) -> String {
    let properties = format!(
        "device.description={} {OWNER}={OWNER_VALUE} {MASTER}={}",
        quote(DESCRIPTION),
        quote(&master.name)
    );
    // The module parser passes property lists on as raw text. Use a different
    // outer delimiter so the property parser receives its own quoted values.
    let properties = properties.replace('\'', "\\'");
    format!("master={} sink_name={} channels=1 channel_map=mono master_channel_map=mono remix=yes sink_properties='{properties}'",quote(&master.name),sink_name(master))
}
struct Native<'a> {
    connection: &'a mut Connection,
    publication_deadline: Option<Instant>,
}
impl Native<'_> {
    fn query(&mut self, command: u32, args: &Payload) -> io::Result<Vec<u8>> {
        let tag = self.connection.request(command, args)?;
        Ok(self.connection.await_answer(tag)?.payload)
    }
}
impl Mixer for Native<'_> {
    fn outputs(&mut self) -> io::Result<Vec<DeviceInfo>> {
        let bytes = self.query(protocol::COMMAND_GET_SINK_INFO_LIST, &Payload::new())?;
        Ok(protocol::read_list(
            &bytes,
            self.connection.version(),
            protocol::read_sink,
        )?)
    }
    fn playback(&mut self) -> io::Result<Vec<StreamInfo>> {
        let bytes = self.query(protocol::COMMAND_GET_SINK_INPUT_INFO_LIST, &Payload::new())?;
        Ok(protocol::read_list(
            &bytes,
            self.connection.version(),
            protocol::read_playback,
        )?)
    }
    fn server(&mut self) -> io::Result<ServerInfo> {
        let bytes = self.query(protocol::COMMAND_GET_SERVER_INFO, &Payload::new())?;
        Ok(protocol::read_server(&mut Reader::over(&bytes))?)
    }
    fn change(&mut self, command: Command) -> io::Result<()> {
        let (number, args) = command
            .encode(self.connection.version())
            .ok_or_else(stale)?;
        self.query(number, &args)?;
        Ok(())
    }
    fn load(&mut self, master: &DeviceInfo) -> io::Result<u32> {
        let mut args = Payload::new();
        args.string("module-remap-sink");
        args.string(&module_arguments(master));
        let module = Reader::over(&self.query(LOAD_MODULE, &args)?).u32()?;
        self.publication_deadline = Some(self.connection.deadline());
        Ok(module)
    }
    fn unload(&mut self, module: u32) -> io::Result<()> {
        let mut args = Payload::new();
        args.u32(module);
        self.query(UNLOAD_MODULE, &args)?;
        Ok(())
    }

    fn wait_for_output_change(&mut self) -> io::Result<()> {
        let deadline = self.publication_deadline.ok_or_else(stale)?;
        self.connection
            .await_change(protocol::EVENT_FACILITY_SINK, deadline)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn master() -> DeviceInfo {
        DeviceInfo {
            index: 1,
            name: "speakers".into(),
            channel_map: vec![1, 2],
            ..DeviceInfo::default()
        }
    }
    fn mono() -> DeviceInfo {
        DeviceInfo {
            index: 4,
            name: "mono".into(),
            owner_module: 7,
            properties: vec![
                (OWNER.into(), "seeddesk-v1".into()),
                (MASTER.into(), "speakers".into()),
            ],
            ..DeviceInfo::default()
        }
    }
    struct Fake {
        outputs: Vec<DeviceInfo>,
        streams: Vec<StreamInfo>,
        default: String,
        changes: Vec<Command>,
        unloads: Vec<u32>,
        fail_move: bool,
        end_before_move: Option<u32>,
        defer_publication: bool,
        pending_output: Option<DeviceInfo>,
        waits: usize,
        fail_wait: bool,
        remove_master_during_publication: bool,
    }
    impl Mixer for Fake {
        fn outputs(&mut self) -> io::Result<Vec<DeviceInfo>> {
            Ok(self.outputs.clone())
        }
        fn playback(&mut self) -> io::Result<Vec<StreamInfo>> {
            Ok(self.streams.clone())
        }
        fn server(&mut self) -> io::Result<ServerInfo> {
            Ok(ServerInfo {
                default_sink: Some(self.default.clone()),
                ..ServerInfo::default()
            })
        }
        fn load(&mut self, _: &DeviceInfo) -> io::Result<u32> {
            if self.defer_publication {
                self.pending_output = Some(mono());
            } else {
                self.outputs.push(mono());
            }
            Ok(7)
        }
        fn unload(&mut self, module: u32) -> io::Result<()> {
            self.unloads.push(module);
            self.outputs.retain(|d| d.owner_module != module);
            self.pending_output = None;
            Ok(())
        }
        fn wait_for_output_change(&mut self) -> io::Result<()> {
            self.waits += 1;
            if self.fail_wait {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if self.remove_master_during_publication {
                self.outputs.retain(|device| device.name != "speakers");
            }
            self.outputs
                .push(self.pending_output.take().expect("the publication"));
            Ok(())
        }
        fn change(&mut self, c: Command) -> io::Result<()> {
            match &c {
                Command::MakeDefault { name, .. } => self.default = name.clone(),
                Command::MoveStream { index, device, .. } => {
                    if self.fail_move {
                        self.fail_move = false;
                        return Err(stale());
                    }
                    if self.end_before_move == Some(*index) {
                        self.streams.retain(|stream| stream.index != *index);
                        return Err(stale());
                    }
                    self.streams
                        .iter_mut()
                        .find(|s| s.index == *index)
                        .unwrap()
                        .device = *device;
                }
                _ => panic!("unexpected mutation"),
            }
            self.changes.push(c);
            Ok(())
        }
    }
    fn mixer() -> Fake {
        Fake {
            outputs: vec![master()],
            streams: vec![
                StreamInfo {
                    index: 10,
                    device: 1,
                    owner_module: INVALID_INDEX,
                    ..StreamInfo::default()
                },
                StreamInfo {
                    index: 11,
                    device: 2,
                    ..StreamInfo::default()
                },
                StreamInfo {
                    index: 12,
                    device: 1,
                    owner_module: 7,
                    ..StreamInfo::default()
                },
            ],
            default: "speakers".into(),
            changes: vec![],
            unloads: vec![],
            fail_move: false,
            end_before_move: None,
            defer_publication: false,
            pending_output: None,
            waits: 0,
            fail_wait: false,
            remove_master_during_publication: false,
        }
    }
    #[test]
    fn mono_waits_for_published_metadata_before_changing_routes() {
        let mut m = mixer();
        m.defer_publication = true;
        enable(&mut m, &master()).unwrap();
        assert_eq!(m.waits, 1);
        assert_eq!(m.default, "mono");
        assert_eq!(m.streams[0].device, 4);
        assert!(m.unloads.is_empty());
    }

    #[test]
    fn missing_publication_retires_only_the_receipted_module() {
        let mut m = mixer();
        m.defer_publication = true;
        m.fail_wait = true;
        assert_eq!(
            enable(&mut m, &master()).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(m.default, "speakers");
        assert_eq!(m.streams[0].device, 1);
        assert_eq!(m.unloads, [7]);
        assert!(m.pending_output.is_none());
    }

    #[test]
    fn a_master_removed_during_publication_never_authorizes_route_changes() {
        let mut m = mixer();
        m.defer_publication = true;
        m.remove_master_during_publication = true;
        assert!(enable(&mut m, &master()).is_err());
        assert!(m.changes.is_empty());
        assert_eq!(m.unloads, [7]);
        assert!(mono_output(&m.outputs, "speakers").is_none());
    }
    #[test]
    fn independent_gain_preserves_other_channels_and_zero_values() {
        let d = DeviceInfo {
            channel_map: vec![1, 2, 5, 6, 7, 3],
            volume: vec![65536, 0, 100, 200, 300, 400],
            ..DeviceInfo::default()
        };
        assert_eq!(
            channel_gain(&d, 7, 500).unwrap(),
            vec![65536, 0, 100, 200, 500, 400]
        );
        assert!(channel_gain(&d, 9, 1).is_err());
        assert!(channel_gain(
            &DeviceInfo {
                volume: vec![],
                ..d
            },
            1,
            1
        )
        .is_err());
    }
    #[test]
    fn stereo_retires_processing_and_preserves_later_deliberate_routes() {
        let mut m = mixer();
        enable(&mut m, &master()).unwrap();
        assert_eq!(m.default, "mono");
        assert_eq!(m.streams[0].device, 4);
        assert_eq!(m.streams[1].device, 2);
        assert_eq!(m.streams[2].device, 1, "the remap never feeds itself");
        m.streams[0].device = 2;
        m.streams.push(StreamInfo {
            index: 13,
            device: 4,
            ..StreamInfo::default()
        });
        m.default = "elsewhere".into();
        disable(&mut m, "speakers", Some(&master())).unwrap();
        assert_eq!(m.default, "elsewhere");
        assert_eq!(m.streams[0].device, 2);
        assert_eq!(m.streams[3].device, 1);
        assert_eq!(m.unloads, [7]);
        assert!(mono_output(&m.outputs, "speakers").is_none());
    }
    #[test]
    fn a_sound_that_ends_before_it_is_moved_stops_neither_way() {
        let mut m = mixer();
        m.end_before_move = Some(10);
        enable(&mut m, &master()).unwrap();
        assert_eq!(m.default, "mono");
        assert!(m.unloads.is_empty());
        m.streams.push(StreamInfo {
            index: 13,
            device: 4,
            ..StreamInfo::default()
        });
        m.end_before_move = Some(13);
        disable(&mut m, "speakers", Some(&master())).unwrap();
        assert_eq!(m.unloads, [7]);
    }
    #[test]
    fn partial_enable_and_disconnected_master_still_retire_the_owned_module() {
        let mut m = mixer();
        m.fail_move = true;
        assert!(enable(&mut m, &master()).is_err());
        assert_eq!(m.default, "speakers");
        assert_eq!(m.unloads, [7]);
        let mut m = mixer();
        enable(&mut m, &master()).unwrap();
        m.outputs.retain(|d| d.name != "speakers");
        assert!(disable(&mut m, "speakers", None).is_err());
        assert_eq!(m.unloads, [7]);
    }
    #[test]
    fn mono_arguments_select_existing_server_mix_and_quote_names_as_data() {
        let args = module_arguments(&master());
        assert_eq!(
            args,
            r#"master="speakers" sink_name=seeddesk_mono_1 channels=1 channel_map=mono master_channel_map=mono remix=yes sink_properties='device.description="Mono listening" seeddesk.mono.owner=seeddesk-v1 seeddesk.mono.master="speakers"'"#
        );
        let unusual = DeviceInfo {
            name: "a'b\"c\\d e".into(),
            ..master()
        };
        assert_eq!(
            module_arguments(&unusual),
            r#"master="a'b\"c\\d e" sink_name=seeddesk_mono_1 channels=1 channel_map=mono master_channel_map=mono remix=yes sink_properties='device.description="Mono listening" seeddesk.mono.owner=seeddesk-v1 seeddesk.mono.master="a\'b\"c\\d e"'"#
        );
        assert_eq!(quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }
}
