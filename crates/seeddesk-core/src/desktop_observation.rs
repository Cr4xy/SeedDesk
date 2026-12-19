//! Bounded, content-free observation of the broker-owned desktop.
//!
//! This is deliberately smaller than the full desktop-state protocol, which
//! also carries client titles, menu entries, scene contents, and
//! generation-private state. An interactive VM agent needs none of that to
//! identify a launch or wait for a canonical window transition, so those
//! fields never cross this boundary.

use serde::{Deserialize, Serialize};

use crate::model::{Point, Rect};

/// The independently versioned shape of one desktop observation.
pub const DESKTOP_OBSERVATION_SCHEMA: u32 = 1;
/// A reply is bounded even if a damaged or deliberately noisy client creates
/// more canonical windows than an interactive caller can usefully inspect.
pub const MAX_OBSERVED_LAUNCHES: usize = 256;
pub const MAX_OBSERVED_WINDOWS: usize = 256;
pub const MAX_OBSERVED_INPUT_EVENTS: usize = 256;
pub const MAX_OBSERVED_INPUT_DEVICES: usize = 64;

/// A prefix of the input source's ordered stream, scoped by the containing
/// broker session. It says nothing about a client's callbacks or presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedInputWatermark {
    pub source_epoch: u64,
    pub serial: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedInputKind {
    DeviceAdded,
    DeviceRemoved,
    Key,
    PointerMotion,
    PointerButton,
    PointerAxis,
    Touch,
    Gesture,
}

/// Monotonic libinput microsecond timestamps are non-unique across events; keys/values are omitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedInputEvent {
    pub source_epoch: u64,
    pub serial: u64,
    pub device_incarnation: u64,
    /// Source ordinal within this device lifetime, including its arrival.
    pub device_serial: u64,
    pub kernel_device: Option<u64>,
    /// Linux inputN ID (unique per boot), never a reusable eventN minor.
    pub kernel_input_id: Option<u64>,
    pub source_micros: Option<u64>,
    pub kind: ObservedInputKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedInputGeneration {
    Pending,
    Applied,
    Failed,
    NotRequired,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedInputProgress {
    pub event: ObservedInputEvent,
    pub broker_routed: bool,
    pub generation: ObservedInputGeneration,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedInput {
    pub source_epoch: u64,
    /// False on missing/repeated/out-of-order serial; separate from bounded history truncation.
    pub ordered: bool,
    pub history_truncated: bool,
    pub events: Vec<ObservedInputProgress>,
    /// Active device slots stay pinned until removal; new devices cannot evict admitted evidence.
    #[serde(default)]
    pub devices: Vec<ObservedInputProgress>,
    pub settled: Option<ObservedInputWatermark>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopObservation {
    pub schema: u32,
    /// The canonical desktop-state revision sampled by this observation.
    pub sequence: u64,
    /// Absent on older brokers; None must never be treated as revision 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_revision: Option<u64>,
    /// Numeric window IDs reset on broker restart; scope handles with this session ID.
    pub session_id: String,
    pub broker_build_id: String,
    pub desktop_build_id: String,
    pub launches_total: usize,
    pub launches_complete: bool,
    pub windows_total: usize,
    pub windows_complete: bool,
    pub outputs: Vec<ObservedOutput>,
    pub launches: Vec<ObservedLaunch>,
    pub windows: Vec<ObservedWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<ObservedInput>,
}

impl DesktopObservation {
    /// Excludes sequence/completion counters so advancing frame evidence cannot destabilize a
    /// settled state.
    #[must_use]
    pub fn same_observable_state(&self, other: &Self) -> bool {
        self.session_id == other.session_id
            && self.broker_build_id == other.broker_build_id
            && self.desktop_build_id == other.desktop_build_id
            && self.launches_total == other.launches_total
            && self.launches_complete == other.launches_complete
            && self.windows_total == other.windows_total
            && self.windows_complete == other.windows_complete
            && self.outputs.len() == other.outputs.len()
            && self
                .outputs
                .iter()
                .zip(&other.outputs)
                .all(|(left, right)| left.same_configuration(right))
            && self.launches == other.launches
            && self.windows == other.windows
    }

    #[must_use]
    pub const fn complete(&self) -> bool {
        self.launches_complete && self.windows_complete
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedOutput {
    pub index: u32,
    pub name: String,
    pub geometry: Rect,
    pub scale_percent: u32,
    pub primary: bool,
    /// Actual output completion, separate from state adoption and frame
    /// callbacks. Virtual outputs which draw nothing have no completed frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendering: Option<ObservedOutputRendering>,
}

impl ObservedOutput {
    fn same_configuration(&self, other: &Self) -> bool {
        self.index == other.index
            && self.name == other.name
            && self.geometry == other.geometry
            && self.scale_percent == other.scale_percent
            && self.primary == other.primary
    }
}

/// Bounded provenance retained by the actual output owner. The incarnation
/// changes when its render lifetime is invalidated, including VT release.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedOutputRendering {
    pub incarnation: u64,
    pub completed: Option<ObservedFrameCompletion>,
}

/// Snapshot at render time, not current broker state; cursor updates can lead broker routing.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedComposition {
    pub state_revision: u64,
    pub scene_revision: u64,
    pub pointer: Point,
    pub dispatched_pointer: Point,
    pub generation_motion_pending: bool,
    /// The contiguous, fully broker-routed and generation-settled input
    /// prefix at render time. Later input or completion cannot relabel this
    /// frame. It establishes ordering, not application or pixel semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_input: Option<ObservedInputWatermark>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedFrameCompletion {
    pub submission: u64,
    pub composition: ObservedComposition,
    pub completion: ObservedFrameCompletionKind,
}

/// Readback != scanout; raw DRM counter and client sequence are separate from driver CRC frame
/// numbers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObservedFrameCompletionKind {
    Scanout {
        sequence: u64,
        device: u64,
        connector: u32,
        crtc: u32,
        raw_sequence: Option<u32>,
    },
    Readback,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedProcess {
    pub pid: u32,
    /// Disambiguates reused PIDs; parent Option is None unless both fields are read atomically
    /// before exit.
    pub start_ticks: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedLaunch {
    pub serial: u64,
    pub application_id: String,
    /// Present while the broker can still name the process-tree root behind
    /// this launch. A surviving canonical window can retain its immutable
    /// launch identity after that root has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<ObservedProcess>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedWindow {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_serial: Option<u64>,
    /// Kernel identity of the native Wayland connection peer, sampled only
    /// while it still matches the process accepted for this connection.
    /// X11 windows and peers whose identity is unavailable leave this absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_process: Option<ObservedProcess>,
    pub mapped: bool,
    pub shown: bool,
    pub focused: bool,
    pub geometry: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u32>,
    pub maximized: bool,
    pub fullscreen: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(sequence: u64) -> DesktopObservation {
        DesktopObservation {
            schema: DESKTOP_OBSERVATION_SCHEMA,
            sequence,
            scene_revision: Some(0),
            session_id: "session".to_owned(),
            broker_build_id: "broker".to_owned(),
            desktop_build_id: "desktop".to_owned(),
            launches_total: 0,
            launches_complete: true,
            windows_total: 0,
            windows_complete: true,
            outputs: Vec::new(),
            launches: Vec::new(),
            windows: Vec::new(),
            input: None,
        }
    }

    #[test]
    fn stability_ignores_the_canonical_sequence() {
        assert!(observation(1).same_observable_state(&observation(2)));
        let mut changed = observation(2);
        changed.desktop_build_id = "replacement".to_owned();
        assert!(!observation(1).same_observable_state(&changed));
    }

    #[test]
    fn completion_does_not_make_unchanged_output_configuration_unstable() {
        let mut before = observation(1);
        before.outputs.push(ObservedOutput {
            index: 0,
            name: "display".to_owned(),
            geometry: Rect {
                x: 0,
                y: 0,
                width: 640,
                height: 480,
            },
            scale_percent: 100,
            primary: true,
            rendering: Some(ObservedOutputRendering {
                incarnation: 1,
                completed: None,
            }),
        });
        let mut after = before.clone();
        after.scene_revision = Some(2);
        after.outputs[0].rendering.as_mut().unwrap().completed = Some(ObservedFrameCompletion {
            submission: 1,
            composition: ObservedComposition {
                state_revision: 2,
                scene_revision: 2,
                pointer: Point { x: 10.0, y: 20.0 },
                dispatched_pointer: Point { x: 10.0, y: 20.0 },
                generation_motion_pending: false,
                consumed_input: None,
            },
            completion: ObservedFrameCompletionKind::Readback,
        });
        assert!(before.same_observable_state(&after));
        after.outputs[0].scale_percent = 125;
        assert!(!before.same_observable_state(&after));
    }

    #[test]
    fn older_output_wire_shapes_withhold_completion_instead_of_inventing_it() {
        let output: ObservedOutput = serde_json::from_value(serde_json::json!({
            "index": 0, "name": "display",
            "geometry": {"x": 0, "y": 0, "width": 640, "height": 480},
            "scale_percent": 100, "primary": true,
        }))
        .unwrap();
        assert!(output.rendering.is_none());
        let mut value = serde_json::to_value(observation(1)).unwrap();
        value.as_object_mut().unwrap().remove("scene_revision");
        assert!(serde_json::from_value::<DesktopObservation>(value)
            .unwrap()
            .scene_revision
            .is_none());
        let composition: ObservedComposition = serde_json::from_value(serde_json::json!({
            "state_revision": 2, "scene_revision": 3,
            "pointer": {"x": 10.0, "y": 20.0},
            "dispatched_pointer": {"x": 10.0, "y": 20.0},
            "generation_motion_pending": false,
        }))
        .unwrap();
        assert!(composition.consumed_input.is_none());
    }

    #[test]
    fn completeness_names_truncation_instead_of_hiding_it() {
        let mut observed = observation(1);
        observed.windows_total = MAX_OBSERVED_WINDOWS + 1;
        observed.windows_complete = false;
        assert!(!observed.complete());
    }

    #[test]
    fn a_process_identity_requires_both_kernel_parts() {
        assert!(serde_json::from_value::<ObservedProcess>(serde_json::json!({"pid": 42})).is_err());
        assert_eq!(
            serde_json::from_value::<ObservedProcess>(serde_json::json!({
                "pid": 42,
                "start_ticks": 9001,
            }))
            .unwrap(),
            ObservedProcess {
                pid: 42,
                start_ticks: 9001,
            }
        );
    }

    #[test]
    fn window_client_identity_is_optional_but_changes_observable_state() {
        let old_wire = serde_json::json!({
            "id": 7,
            "application_id": "terminal",
            "launch_serial": 4,
            "mapped": true,
            "shown": true,
            "focused": true,
            "geometry": {"x": 0, "y": 0, "width": 300, "height": 200},
            "maximized": false,
            "fullscreen": false,
        });
        let window: ObservedWindow = serde_json::from_value(old_wire).unwrap();
        assert_eq!(window.client_process, None);
        assert!(serde_json::to_value(&window)
            .unwrap()
            .get("client_process")
            .is_none());
        let mut before = observation(1);
        before.windows_total = 1;
        before.windows.push(window);
        let mut after = before.clone();
        after.windows[0].client_process = Some(ObservedProcess {
            pid: 43,
            start_ticks: 9002,
        });
        assert!(!before.same_observable_state(&after));
        let encoded = serde_json::to_value(&after).unwrap();
        assert_eq!(
            serde_json::from_value::<DesktopObservation>(encoded).unwrap(),
            after
        );
    }
}
