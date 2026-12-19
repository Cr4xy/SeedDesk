//! What a mixer asks the sound server to change, and the lists it asks the
//! server to describe.
//!
//! [`Command`] is a change in the terms a window offers it — this output's
//! volume, that program's stream moved to another device — and
//! [`Command::encode`] is the one place that turns it into the command number
//! and arguments the protocol states it in, for the version a connection
//! settled on. [`Subject`] is one of the lists a server describes, the
//! notifications that say it changed, and the question that asks for it
//! again.

use super::protocol::{
    by_index, by_index_and_no_name, CARD_VERSION, COMMAND_GET_CARD_INFO_LIST,
    COMMAND_GET_SERVER_INFO, COMMAND_GET_SINK_INFO_LIST, COMMAND_GET_SINK_INPUT_INFO_LIST,
    COMMAND_GET_SOURCE_INFO_LIST, COMMAND_GET_SOURCE_OUTPUT_INFO_LIST, COMMAND_KILL_SINK_INPUT,
    COMMAND_KILL_SOURCE_OUTPUT, COMMAND_MOVE_SINK_INPUT, COMMAND_MOVE_SOURCE_OUTPUT,
    COMMAND_SET_CARD_PROFILE, COMMAND_SET_DEFAULT_SINK, COMMAND_SET_DEFAULT_SOURCE,
    COMMAND_SET_SINK_INPUT_MUTE, COMMAND_SET_SINK_INPUT_VOLUME, COMMAND_SET_SINK_MUTE,
    COMMAND_SET_SINK_PORT, COMMAND_SET_SINK_VOLUME, COMMAND_SET_SOURCE_MUTE,
    COMMAND_SET_SOURCE_OUTPUT_MUTE, COMMAND_SET_SOURCE_OUTPUT_VOLUME, COMMAND_SET_SOURCE_PORT,
    COMMAND_SET_SOURCE_VOLUME, COMMAND_SUSPEND_SINK, COMMAND_SUSPEND_SOURCE, EVENT_FACILITY_CARD,
    EVENT_FACILITY_SERVER, EVENT_FACILITY_SINK, EVENT_FACILITY_SINK_INPUT, EVENT_FACILITY_SOURCE,
    EVENT_FACILITY_SOURCE_OUTPUT, PORT_VERSION, RECORDING_VOLUME_VERSION,
};
use super::wire::Payload;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DeviceKind {
    Output,
    Input,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StreamKind {
    Playback,
    Recording,
}

impl StreamKind {
    #[must_use]
    pub const fn device_kind(self) -> DeviceKind {
        match self {
            Self::Playback => DeviceKind::Output,
            Self::Recording => DeviceKind::Input,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    DeviceVolume {
        kind: DeviceKind,
        index: u32,
        channels: Vec<u32>,
    },
    DeviceMute {
        kind: DeviceKind,
        index: u32,
        muted: bool,
    },
    /// Turning a device off leaves it in the machine and stops it carrying
    /// anything, which is what a person means by switching a speaker off.
    Suspend {
        kind: DeviceKind,
        index: u32,
        suspended: bool,
    },
    MakeDefault {
        kind: DeviceKind,
        name: String,
    },
    ChoosePort {
        kind: DeviceKind,
        index: u32,
        port: String,
    },
    StreamVolume {
        kind: StreamKind,
        index: u32,
        channels: Vec<u32>,
    },
    StreamMute {
        kind: StreamKind,
        index: u32,
        muted: bool,
    },
    MoveStream {
        kind: StreamKind,
        index: u32,
        device: u32,
    },
    EndStream {
        kind: StreamKind,
        index: u32,
    },
    ChooseProfile {
        card: u32,
        profile: String,
    },
    /// A server-side mono remap and its route transaction, carried out by
    /// the follower rather than encoded as one native packet.
    Mono {
        output: u32,
        enabled: bool,
    },
    /// Synthetic refresh command: has no single native packet (`Command::encode` returns `None`)
    /// because the follower answers it by re-querying every `Subject`.
    Reread,
}

impl Command {
    /// What this command was trying to do, for the one line a window shows
    /// when the server refuses it: it finishes the sentence "Could not …".
    #[must_use]
    pub const fn attempt(&self) -> &'static str {
        match self {
            Self::DeviceVolume { .. } | Self::StreamVolume { .. } => "set that volume",
            Self::DeviceMute { .. } | Self::StreamMute { .. } => "change that mute",
            Self::Suspend { .. } => "switch that device",
            Self::MakeDefault { .. } => "make that the default device",
            Self::ChoosePort { .. } => "choose that connector",
            Self::MoveStream { .. } => "move that program",
            Self::EndStream { .. } => "end that program's stream",
            Self::ChooseProfile { .. } => "put that card in that arrangement",
            Self::Mono { .. } => "change mono listening",
            Self::Reread => "ask about the machine's sound",
        }
    }

    /// This command as the number and arguments the protocol states it in at
    /// `version`, or nothing for a command a server of that version is too old
    /// to be given — and for [`Command::Reread`], which is no one command.
    #[must_use]
    pub fn encode(&self, version: u32) -> Option<(u32, Payload)> {
        Some(match self {
            Self::Reread | Self::Mono { .. } => return None,
            Self::DeviceVolume {
                kind,
                index,
                channels,
            } => {
                let mut payload = by_index_and_no_name(*index);
                payload.cvolume(channels);
                (
                    match kind {
                        DeviceKind::Output => COMMAND_SET_SINK_VOLUME,
                        DeviceKind::Input => COMMAND_SET_SOURCE_VOLUME,
                    },
                    payload,
                )
            }
            Self::DeviceMute { kind, index, muted } => {
                let mut payload = by_index_and_no_name(*index);
                payload.boolean(*muted);
                (
                    match kind {
                        DeviceKind::Output => COMMAND_SET_SINK_MUTE,
                        DeviceKind::Input => COMMAND_SET_SOURCE_MUTE,
                    },
                    payload,
                )
            }
            Self::Suspend {
                kind,
                index,
                suspended,
            } => {
                let mut payload = by_index_and_no_name(*index);
                payload.boolean(*suspended);
                (
                    match kind {
                        DeviceKind::Output => COMMAND_SUSPEND_SINK,
                        DeviceKind::Input => COMMAND_SUSPEND_SOURCE,
                    },
                    payload,
                )
            }
            Self::MakeDefault { kind, name } => {
                let mut payload = Payload::new();
                payload.string(name);
                (
                    match kind {
                        DeviceKind::Output => COMMAND_SET_DEFAULT_SINK,
                        DeviceKind::Input => COMMAND_SET_DEFAULT_SOURCE,
                    },
                    payload,
                )
            }
            Self::ChoosePort { kind, index, port } => {
                if version < PORT_VERSION {
                    return None;
                }
                let mut payload = by_index_and_no_name(*index);
                payload.string(port);
                (
                    match kind {
                        DeviceKind::Output => COMMAND_SET_SINK_PORT,
                        DeviceKind::Input => COMMAND_SET_SOURCE_PORT,
                    },
                    payload,
                )
            }
            Self::StreamVolume {
                kind,
                index,
                channels,
            } => {
                if *kind == StreamKind::Recording && version < RECORDING_VOLUME_VERSION {
                    return None;
                }
                let mut payload = by_index(*index);
                payload.cvolume(channels);
                (
                    match kind {
                        StreamKind::Playback => COMMAND_SET_SINK_INPUT_VOLUME,
                        StreamKind::Recording => COMMAND_SET_SOURCE_OUTPUT_VOLUME,
                    },
                    payload,
                )
            }
            Self::StreamMute { kind, index, muted } => {
                if *kind == StreamKind::Recording && version < RECORDING_VOLUME_VERSION {
                    return None;
                }
                let mut payload = by_index(*index);
                payload.boolean(*muted);
                (
                    match kind {
                        StreamKind::Playback => COMMAND_SET_SINK_INPUT_MUTE,
                        StreamKind::Recording => COMMAND_SET_SOURCE_OUTPUT_MUTE,
                    },
                    payload,
                )
            }
            Self::MoveStream {
                kind,
                index,
                device,
            } => {
                let mut payload = by_index(*index);
                payload.u32(*device);
                payload.no_string();
                (
                    match kind {
                        StreamKind::Playback => COMMAND_MOVE_SINK_INPUT,
                        StreamKind::Recording => COMMAND_MOVE_SOURCE_OUTPUT,
                    },
                    payload,
                )
            }
            Self::EndStream { kind, index } => (
                match kind {
                    StreamKind::Playback => COMMAND_KILL_SINK_INPUT,
                    StreamKind::Recording => COMMAND_KILL_SOURCE_OUTPUT,
                },
                by_index(*index),
            ),
            Self::ChooseProfile { card, profile } => {
                if version < CARD_VERSION {
                    return None;
                }
                let mut payload = by_index_and_no_name(*card);
                payload.string(profile);
                (COMMAND_SET_CARD_PROFILE, payload)
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Subject {
    Server,
    Outputs,
    Inputs,
    Playback,
    Recording,
    Cards,
}

impl Subject {
    pub const ALL: [Self; 6] = [
        Self::Server,
        Self::Outputs,
        Self::Inputs,
        Self::Playback,
        Self::Recording,
        Self::Cards,
    ];

    /// The list as a person reads it named in a sentence.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Server => "the sound server",
            Self::Outputs => "the outputs",
            Self::Inputs => "the inputs",
            Self::Playback => "what is playing",
            Self::Recording => "what is listening",
            Self::Cards => "the sound cards",
        }
    }

    #[must_use]
    pub const fn command(self) -> u32 {
        match self {
            Self::Server => COMMAND_GET_SERVER_INFO,
            Self::Outputs => COMMAND_GET_SINK_INFO_LIST,
            Self::Inputs => COMMAND_GET_SOURCE_INFO_LIST,
            Self::Playback => COMMAND_GET_SINK_INPUT_INFO_LIST,
            Self::Recording => COMMAND_GET_SOURCE_OUTPUT_INFO_LIST,
            Self::Cards => COMMAND_GET_CARD_INFO_LIST,
        }
    }

    /// Whether a server of `version` describes this list at all. Cards came
    /// with version 15; every other list is older than any rung of the ladder.
    #[must_use]
    pub const fn described_at(self, version: u32) -> bool {
        match self {
            Self::Cards => version >= CARD_VERSION,
            _ => true,
        }
    }

    /// Which notifications mean this list has changed. The server's own
    /// notification changes which device is the default one, so it reaches
    /// both device lists as well as the server's own description.
    #[must_use]
    pub const fn touched_by(self, facility: u32) -> bool {
        match self {
            Self::Server => facility == EVENT_FACILITY_SERVER,
            Self::Outputs => facility == EVENT_FACILITY_SINK || facility == EVENT_FACILITY_SERVER,
            Self::Inputs => facility == EVENT_FACILITY_SOURCE || facility == EVENT_FACILITY_SERVER,
            Self::Playback => facility == EVENT_FACILITY_SINK_INPUT,
            Self::Recording => facility == EVENT_FACILITY_SOURCE_OUTPUT,
            Self::Cards => facility == EVENT_FACILITY_CARD,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, DeviceKind, StreamKind, Subject};
    use crate::sound::protocol::{
        CARD_VERSION, COMMAND_KILL_SOURCE_OUTPUT, COMMAND_MOVE_SINK_INPUT, COMMAND_SET_SINK_VOLUME,
        COMMAND_SET_SOURCE_MUTE, EVENT_FACILITY_CARD, EVENT_FACILITY_SERVER, EVENT_FACILITY_SINK,
        EVENT_FACILITY_SINK_INPUT, EVENT_FACILITY_SOURCE, EVENT_FACILITY_SOURCE_OUTPUT,
        PORT_VERSION, RECORDING_VOLUME_VERSION, VERSION_LADDER,
    };
    use crate::sound::wire::{Reader, INVALID_INDEX};

    #[test]
    fn a_notification_reaches_exactly_the_lists_it_can_have_changed() {
        assert!(Subject::Outputs.touched_by(EVENT_FACILITY_SINK));
        assert!(!Subject::Outputs.touched_by(EVENT_FACILITY_SOURCE));
        assert!(
            Subject::Outputs.touched_by(EVENT_FACILITY_SERVER),
            "the server's own notification is what says the default output changed"
        );
        assert!(Subject::Inputs.touched_by(EVENT_FACILITY_SERVER));
        assert!(Subject::Playback.touched_by(EVENT_FACILITY_SINK_INPUT));
        assert!(!Subject::Playback.touched_by(EVENT_FACILITY_SINK));
        assert!(Subject::Recording.touched_by(EVENT_FACILITY_SOURCE_OUTPUT));
        assert!(Subject::Cards.touched_by(EVENT_FACILITY_CARD));
        assert!(!Subject::Cards.touched_by(EVENT_FACILITY_SERVER));
    }

    #[test]
    fn every_subject_says_what_it_is_and_asks_a_command_of_its_own() {
        let mut commands = Vec::new();
        for subject in Subject::ALL {
            assert!(!subject.label().is_empty());
            commands.push(subject.command());
        }
        commands.sort_unstable();
        commands.dedup();
        assert_eq!(commands.len(), Subject::ALL.len());
        assert!(!Subject::Cards.described_at(CARD_VERSION - 1));
        assert!(Subject::Cards.described_at(CARD_VERSION));
        assert!(Subject::Outputs.described_at(13));
    }

    fn every_command() -> Vec<Command> {
        vec![
            Command::DeviceVolume {
                kind: DeviceKind::Output,
                index: 0,
                channels: vec![0],
            },
            Command::DeviceMute {
                kind: DeviceKind::Input,
                index: 0,
                muted: true,
            },
            Command::Suspend {
                kind: DeviceKind::Output,
                index: 0,
                suspended: true,
            },
            Command::MakeDefault {
                kind: DeviceKind::Output,
                name: "x".to_owned(),
            },
            Command::ChoosePort {
                kind: DeviceKind::Output,
                index: 0,
                port: "x".to_owned(),
            },
            Command::StreamVolume {
                kind: StreamKind::Playback,
                index: 0,
                channels: vec![0],
            },
            Command::StreamMute {
                kind: StreamKind::Recording,
                index: 0,
                muted: false,
            },
            Command::MoveStream {
                kind: StreamKind::Playback,
                index: 0,
                device: 1,
            },
            Command::EndStream {
                kind: StreamKind::Playback,
                index: 0,
            },
            Command::ChooseProfile {
                card: 0,
                profile: "off".to_owned(),
            },
            Command::Reread,
            Command::Mono {
                output: 0,
                enabled: true,
            },
        ]
    }

    #[test]
    fn every_command_says_what_it_was_trying_to_do() {
        for command in every_command() {
            let attempt = command.attempt();
            assert!(!attempt.is_empty());
            assert!(
                attempt.chars().next().is_some_and(char::is_lowercase),
                "an attempt finishes the sentence 'Could not …': {attempt}"
            );
        }
    }

    #[test]
    fn every_change_is_one_command_at_the_top_rung_and_a_reread_is_none() {
        for command in every_command() {
            assert_eq!(
                command.encode(VERSION_LADDER[0]).is_none(),
                matches!(command, Command::Reread | Command::Mono { .. }),
                "{command:?}"
            );
        }
    }

    #[test]
    fn a_device_is_named_by_its_index_and_keeps_the_balance_it_was_given() {
        let (number, payload) = Command::DeviceVolume {
            kind: DeviceKind::Output,
            index: 4,
            channels: vec![65536, 32768],
        }
        .encode(VERSION_LADDER[0])
        .expect("a volume");
        assert_eq!(number, COMMAND_SET_SINK_VOLUME);
        let mut reader = Reader::over(payload.bytes());
        assert_eq!(reader.u32().unwrap(), 4);
        assert_eq!(
            reader.string().unwrap(),
            None,
            "an index still names the same device after somebody renames it"
        );
        assert_eq!(reader.cvolume().unwrap(), vec![65536, 32768]);
        assert!(reader.is_finished());

        let (number, payload) = Command::DeviceMute {
            kind: DeviceKind::Input,
            index: 2,
            muted: true,
        }
        .encode(VERSION_LADDER[0])
        .expect("a mute");
        assert_eq!(number, COMMAND_SET_SOURCE_MUTE);
        let mut reader = Reader::over(payload.bytes());
        assert_eq!(reader.u32().unwrap(), 2);
        assert_eq!(reader.string().unwrap(), None);
        assert!(reader.boolean().unwrap());
    }

    #[test]
    fn a_stream_is_moved_and_ended_by_its_own_index() {
        let (number, payload) = Command::MoveStream {
            kind: StreamKind::Playback,
            index: 7,
            device: 1,
        }
        .encode(VERSION_LADDER[0])
        .expect("a move");
        assert_eq!(number, COMMAND_MOVE_SINK_INPUT);
        let mut reader = Reader::over(payload.bytes());
        assert_eq!(reader.u32().unwrap(), 7);
        assert_eq!(reader.u32().unwrap(), 1);
        assert_eq!(reader.string().unwrap(), None);

        let (number, payload) = Command::EndStream {
            kind: StreamKind::Recording,
            index: 3,
        }
        .encode(VERSION_LADDER[0])
        .expect("an end");
        assert_eq!(number, COMMAND_KILL_SOURCE_OUTPUT);
        assert_eq!(Reader::over(payload.bytes()).u32().unwrap(), 3);
        assert_ne!(3, INVALID_INDEX);
    }

    #[test]
    fn a_server_too_old_for_a_change_is_given_nothing() {
        let port = Command::ChoosePort {
            kind: DeviceKind::Input,
            index: 0,
            port: "analog-input-mic".to_owned(),
        };
        assert!(port.encode(PORT_VERSION - 1).is_none());
        assert!(port.encode(PORT_VERSION).is_some());
        let recording = Command::StreamVolume {
            kind: StreamKind::Recording,
            index: 0,
            channels: vec![0],
        };
        assert!(recording.encode(RECORDING_VOLUME_VERSION - 1).is_none());
        assert!(
            Command::StreamVolume {
                kind: StreamKind::Playback,
                index: 0,
                channels: vec![0],
            }
            .encode(13)
            .is_some(),
            "a program's playback has had a volume of its own all along"
        );
        let profile = Command::ChooseProfile {
            card: 0,
            profile: "off".to_owned(),
        };
        assert!(profile.encode(CARD_VERSION - 1).is_none());
        assert!(profile.encode(CARD_VERSION).is_some());
    }

    #[test]
    fn a_stream_is_attached_to_a_device_of_its_own_direction() {
        assert_eq!(StreamKind::Playback.device_kind(), DeviceKind::Output);
        assert_eq!(StreamKind::Recording.device_kind(), DeviceKind::Input);
    }
}
