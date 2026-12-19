//! Metadata observed in the host's visible PipeWire graph: running Camera-role
//! nodes and active readers of open microphones.
//!
//! Pure data and graph reduction only. No camera permission, native connection
//! or media stream lives here. Owner names are server facts, not authenticated
//! application identities; missing coverage never means off.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The exact `media.class` under which PipeWire's Pulse interface lists a
/// recording stream.
const LISTED_RECORDING_CLASS: &str = "Stream/Input/Audio";

/// Who reads an open microphone, from PipeWire's own graph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrophoneUse {
    /// Working streams of the class the sound server lists.
    pub recording: usize,
    /// Such a use started lately; only the desktop's mailbox sets this.
    pub recording_recent: bool,
    /// Microphones that anything else reads (or an unknown reader once synced).
    pub unlisted: usize,
    /// Such a use started lately; only the desktop's mailbox sets this.
    pub unlisted_recent: bool,
}

/// Microphone uses that started since the last report from this graph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrophoneStarts {
    pub recording: bool,
    pub unlisted: bool,
}

impl MicrophoneStarts {
    pub fn any(self) -> bool {
        self.recording || self.unlisted
    }
}

/// PipeWire pauses an idle node unless `node.pause-on-idle` is present with a
/// value other than `true` or `1` (absent means it pauses).
pub(super) fn parses_works_when_idle(value: Option<&str>) -> bool {
    value.is_some_and(|value| value != "true" && value != "1")
}

fn microphone_class(class: &str) -> bool {
    matches!(class, "Audio/Source" | "Audio/Duplex")
        || class.starts_with("Audio/Source/")
        || class.starts_with("Audio/Duplex/")
}

/// What this connection has actually established. Even `Observed` covers only
/// Camera-role nodes the host PipeWire server made visible to this client.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CameraCoverage {
    #[default]
    Unknown,
    Syncing,
    Observed,
    Unavailable {
        reason: String,
    },
}

/// Scoped by connection incarnation so reconnecting never revives stale nodes even if cookie and
/// IDs repeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraServer {
    pub connection: u64,
    pub cookie: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraNodeIdentity {
    pub connection: u64,
    pub global_id: u32,
    pub incarnation: u64,
    pub object_serial: Option<u64>,
}

/// Server-supplied attribution, not an authenticated application principal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraOwner {
    pub client_id: Option<u32>,
    pub application_id: Option<String>,
    pub application_name: Option<String>,
    pub process_id: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningCameraNode {
    pub identity: CameraNodeIdentity,
    pub owner: CameraOwner,
    pub device_id: Option<u32>,
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraSnapshot {
    pub coverage: CameraCoverage,
    pub server: Option<CameraServer>,
    /// Known running Camera-role nodes, including while a new sync is pending.
    /// These are graph objects, not a count of physical cameras or video users.
    pub running: Vec<RunningCameraNode>,
    /// Visible Camera-role nodes whose current state could not be read.
    pub unreadable_nodes: usize,
    /// A camera started lately; it may still run or may have stopped. Only the
    /// desktop's mailbox sets this; the graph and the watcher leave it false.
    /// Kept apart from `running`, which stays the truth about now.
    pub recent: bool,
    pub microphones: MicrophoneUse,
}

impl CameraSnapshot {
    /// Whether the media server is actively watched. Syncing with a server counts as covered (every
    /// new node triggers a resync while events keep running current); Unknown, Unavailable, or
    /// Syncing without a server do not.
    pub fn covered(&self) -> bool {
        match self.coverage {
            CameraCoverage::Observed => true,
            CameraCoverage::Syncing => self.server.is_some(),
            CameraCoverage::Unknown | CameraCoverage::Unavailable { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeProperties {
    pub object_serial: Option<u64>,
    pub camera_role: Option<bool>,
    pub media_class: Option<String>,
    /// The node carries `node.pause-on-idle` with a value other than `true` or
    /// `1`, so PipeWire keeps processing it while idle.
    pub works_when_idle: bool,
    pub owner: CameraOwner,
    pub device_id: Option<u32>,
    pub name: Option<String>,
    pub description: Option<String>,
}

struct Node {
    identity: CameraNodeIdentity,
    properties: NodeProperties,
    state: Option<i32>,
    told: bool,
}

/// Idle (state 2) stays active when works_when_idle is set, which WirePlumber sets on microphones.
fn works(node: &Node) -> bool {
    match node.state {
        Some(3) => true,
        Some(2) => node.properties.works_when_idle,
        _ => false,
    }
}

/// At most one barrier is in flight. A global discovered during that barrier
/// needs another one, because its bind was issued after the first sync request.
#[derive(Default)]
pub struct SyncBarrier {
    pending: Option<i32>,
    again: bool,
}

impl SyncBarrier {
    pub fn request(&mut self) {
        self.again = true;
    }
    pub fn begin(&mut self) -> bool {
        self.pending.is_none() && std::mem::take(&mut self.again)
    }
    pub fn issued(&mut self, sequence: i32) {
        self.pending = Some(sequence);
    }
    pub fn complete(&mut self, id: u32, sequence: i32) -> Option<bool> {
        if id != 0 || self.pending != Some(sequence) {
            return None;
        }
        self.pending = None;
        Some(!self.again)
    }
}

/// Pure graph reducer shared by the native callbacks and deterministic fixtures.
/// Object incarnations reject obsolete callbacks after global-ID reuse.
pub struct Graph {
    connection: u64,
    next_incarnation: u64,
    cookie: Option<u32>,
    synced: bool,
    started: bool,
    nodes: BTreeMap<u32, Node>,
    links: BTreeMap<u32, (u32, u32)>,
    recording_readers: BTreeSet<u32>,
    unlisted_microphones: BTreeSet<u32>,
    microphone_starts: MicrophoneStarts,
}

impl Graph {
    pub fn new(connection: u64) -> Self {
        Self {
            connection,
            next_incarnation: 0,
            cookie: None,
            synced: false,
            started: false,
            nodes: BTreeMap::new(),
            links: BTreeMap::new(),
            recording_readers: BTreeSet::new(),
            unlisted_microphones: BTreeSet::new(),
            microphone_starts: MicrophoneStarts::default(),
        }
    }

    pub fn server(&mut self, cookie: u32) {
        if self.cookie.is_some_and(|old| old != cookie) {
            self.nodes.clear();
            self.links.clear();
            self.synced = false;
        }
        self.cookie = Some(cookie);
        self.update_microphones();
    }

    pub fn server_cookie(&self) -> Option<u32> {
        self.cookie
    }

    pub fn take_started(&mut self) -> bool {
        std::mem::take(&mut self.started)
    }

    pub fn take_microphone_starts(&mut self) -> MicrophoneStarts {
        std::mem::take(&mut self.microphone_starts)
    }

    pub fn add(&mut self, global_id: u32, properties: NodeProperties) -> CameraNodeIdentity {
        self.next_incarnation += 1;
        let identity = CameraNodeIdentity {
            connection: self.connection,
            global_id,
            incarnation: self.next_incarnation,
            object_serial: properties.object_serial,
        };
        self.nodes.insert(
            global_id,
            Node {
                identity,
                properties,
                state: None,
                told: false,
            },
        );
        self.synced = false;
        self.update_microphones();
        identity
    }

    /// Records a registry link between two node globals. Its registry entry is
    /// complete, so no binding is created and `synced` stays unchanged.
    pub fn link(&mut self, id: u32, output_node: u32, input_node: u32) {
        if let Some((old_output, old_input)) = self.links.insert(id, (output_node, input_node)) {
            if (old_output, old_input) != (output_node, input_node) {
                self.note_removed_link(old_output, old_input);
            }
        }
        self.update_microphones();
    }

    pub fn info(
        &mut self,
        identity: CameraNodeIdentity,
        state: Option<i32>,
        properties: Option<NodeProperties>,
    ) {
        let Some(node) = self
            .nodes
            .get_mut(&identity.global_id)
            .filter(|node| node.identity == identity)
        else {
            return;
        };
        let was_running = node.properties.camera_role == Some(true) && node.state == Some(3);
        if let Some(state) = state {
            node.state = (-1..=3).contains(&state).then_some(state);
            if node.state.is_some() {
                node.told = true;
            }
        }
        if let Some(mut properties) = properties {
            // Role and serial are also registry facts. A full node dictionary
            // can omit them; omission never erases the incarnation's identity.
            properties.camera_role = properties.camera_role.or(node.properties.camera_role);
            properties.object_serial = node.properties.object_serial;
            // The sound server takes a stream's class once, from the registry
            // entry; a later class is only the program's own word.
            properties.media_class = node.properties.media_class.clone();
            // The server acts on `node.pause-on-idle` at the moment a node goes
            // idle, and a program can set it back afterwards.
            properties.works_when_idle |= node.properties.works_when_idle;
            node.properties = properties;
        }
        let is_running = node.properties.camera_role == Some(true) && node.state == Some(3);
        if !was_running && is_running {
            self.started = true;
        }
        self.update_microphones();
    }

    pub fn unreadable(&mut self, identity: CameraNodeIdentity) {
        if let Some(node) = self
            .nodes
            .get_mut(&identity.global_id)
            .filter(|node| node.identity == identity)
        {
            node.state = None;
            self.update_microphones();
        }
    }

    pub fn remove(&mut self, identity: CameraNodeIdentity) {
        if self
            .nodes
            .get(&identity.global_id)
            .is_some_and(|node| node.identity == identity)
        {
            self.remove_links_for_node(identity.global_id);
            self.nodes.remove(&identity.global_id);
            self.update_microphones();
        }
    }

    pub fn set_synced(&mut self, synced: bool) {
        self.synced = synced;
        self.update_microphones();
    }

    /// A registry removal names a current global, including a link or a node
    /// we could not bind. Proxy callbacks must instead use the
    /// incarnation-checked remove.
    pub fn remove_global(&mut self, global_id: u32) -> bool {
        let mut removed = false;
        if let Some((output_id, input_id)) = self.links.remove(&global_id) {
            self.note_removed_link(output_id, input_id);
            removed = true;
        }
        if self.nodes.contains_key(&global_id) {
            self.remove_links_for_node(global_id);
            self.nodes.remove(&global_id);
            removed = true;
        }
        if removed {
            self.update_microphones();
        }
        removed
    }

    fn remove_links_for_node(&mut self, node_id: u32) {
        let gone: Vec<(u32, (u32, u32))> = self
            .links
            .iter()
            .filter(|(_, &(output_id, input_id))| output_id == node_id || input_id == node_id)
            .map(|(&id, &ends)| (id, ends))
            .collect();
        for (id, (output_id, input_id)) in gone {
            self.links.remove(&id);
            self.note_removed_link(output_id, input_id);
        }
    }

    fn note_removed_link(&mut self, output_id: u32, input_id: u32) {
        let mic_works = self.nodes.get(&output_id).is_some_and(|mic| {
            mic.properties
                .media_class
                .as_deref()
                .is_some_and(microphone_class)
                && works(mic)
        });
        if !mic_works {
            return;
        }
        let reader_untold = self.nodes.get(&input_id).is_none_or(|reader| !reader.told);
        if reader_untold {
            self.microphone_starts.unlisted = true;
        }
    }

    fn microphone_sets(&self) -> (BTreeSet<u32>, BTreeSet<u32>) {
        let mut recording = BTreeSet::new();
        let mut unlisted = BTreeSet::new();
        for &(output_id, input_id) in self.links.values() {
            let Some(mic) = self.nodes.get(&output_id) else {
                continue;
            };
            if !mic
                .properties
                .media_class
                .as_deref()
                .is_some_and(microphone_class)
                || !works(mic)
            {
                continue;
            }
            match self.nodes.get(&input_id) {
                Some(reader) if reader.state.is_some() => {
                    if works(reader) {
                        if reader.properties.media_class.as_deref() == Some(LISTED_RECORDING_CLASS)
                        {
                            recording.insert(input_id);
                        } else {
                            unlisted.insert(output_id);
                        }
                    }
                }
                _ => {
                    if self.synced {
                        unlisted.insert(output_id);
                    }
                }
            }
        }
        (recording, unlisted)
    }

    fn update_microphones(&mut self) {
        let (recording, unlisted) = self.microphone_sets();
        let new_recording = recording
            .iter()
            .any(|id| !self.recording_readers.contains(id));
        let new_unlisted = unlisted
            .iter()
            .any(|id| !self.unlisted_microphones.contains(id));
        if (new_recording || new_unlisted) && !recording.is_empty() {
            self.microphone_starts.recording = true;
        }
        if new_unlisted {
            self.microphone_starts.unlisted = true;
        }
        self.recording_readers = recording;
        self.unlisted_microphones = unlisted;
    }

    pub fn snapshot(&self) -> CameraSnapshot {
        CameraSnapshot {
            coverage: if self.synced && self.cookie.is_some() {
                CameraCoverage::Observed
            } else {
                CameraCoverage::Syncing
            },
            server: self.cookie.map(|cookie| CameraServer {
                connection: self.connection,
                cookie,
            }),
            running: self
                .nodes
                .values()
                .filter(|node| node.properties.camera_role == Some(true) && node.state == Some(3))
                .map(|node| RunningCameraNode {
                    identity: node.identity,
                    owner: node.properties.owner.clone(),
                    device_id: node.properties.device_id,
                    name: node.properties.name.clone(),
                    description: node.properties.description.clone(),
                })
                .collect(),
            unreadable_nodes: self
                .nodes
                .values()
                .filter(|node| node.properties.camera_role == Some(true) && node.state.is_none())
                .count(),
            recent: false,
            microphones: MicrophoneUse {
                recording: self.recording_readers.len(),
                recording_recent: false,
                unlisted: self.unlisted_microphones.len(),
                unlisted_recent: false,
            },
        }
    }
}
