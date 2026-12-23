//! `footage.json`, what a recording says about every frame of its video:
//! when it is, where the pointer is, and where every window and control the
//! person sees is, in the video's own pixels. `FOOTAGE.md` describes the
//! format for its readers; this writes it.

use serde::Serialize;
use std::collections::HashMap;

pub(super) const SIDECAR_FILE: &str = "footage.json";
pub(super) const FORMAT: &str = "seeddesk-footage";
pub(super) const VERSION: u32 = 1;

/// A rectangle in video pixels: left, top, width, height.
pub(super) type Box4 = [f64; 4];

#[derive(Serialize)]
pub(super) struct Sidecar {
    pub(super) format: &'static str,
    pub(super) version: u32,
    pub(super) seeddesk: SeedDesk,
    pub(super) video: Video,
    /// The sound file; set once the recording has ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) audio: Option<Audio>,
    pub(super) display: Display,
    pub(super) script: ScriptRecord,
    /// Whether the frames were composed without the pointer, for a film to
    /// draw its own along `frames[i].pointer`, which says where it is still.
    pub(super) pointer_hidden: bool,
    /// `full` when a render daemon drew the theme's whole background behind
    /// every frame; absent where the broker drew its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) theme_artwork: Option<&'static str>,
    /// True when script alone determines every frame identically; false when showing the real-time
    /// browser, internet, or a repository app's background half following the host clock.
    pub(super) exact: bool,
    /// `internet` when the script's browser could reach public hosts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) network: Option<&'static str>,
    /// A script line failed: the video and frames stop at the last frame
    /// kept before it, and `marks/failed.png` shows the screen then. Absent
    /// from a whole recording.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) incomplete: bool,
    pub(super) marks: Vec<Mark>,
    /// Every press of a pointer button, in the order they went down.
    pub(super) presses: Vec<Press>,
    pub(super) sounds: Vec<Sound>,
    pub(super) keys: Vec<Key>,
    /// Every distinct arrangement of windows and controls, which frames name
    /// by index: a desktop standing still for a minute is one layout.
    pub(super) layouts: Vec<Layout>,
    pub(super) frames: Vec<Frame>,
    #[serde(skip)]
    known: HashMap<String, usize>,
}

#[derive(Serialize, Debug, PartialEq)]
pub(super) struct SeedDesk {
    /// The commit its sources stood on, whole; absent when the build names
    /// none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) commit: Option<String>,
    /// The build's identity, as every SeedDesk executable names its own: the
    /// commit, with `-dirty` when uncommitted changes were built in.
    pub(super) build: String,
}

impl SeedDesk {
    pub(super) fn of_build(build: &str) -> Self {
        let commit = build.split('-').next().unwrap_or_default();
        let whole = commit.len() == 40
            && commit
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        Self {
            commit: whole.then(|| commit.to_owned()),
            build: build.to_owned(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Video {
    pub(super) file: &'static str,
    pub(super) codec: &'static str,
    pub(super) width: u32,
    pub(super) height: u32,
    /// Frames a second, exactly: `numerator / denominator`.
    pub(super) rate: Rate,
    pub(super) frames: u64,
}

/// The sound file, as long as the video to the nearest sample.
#[derive(Serialize)]
pub(super) struct Audio {
    pub(super) file: &'static str,
    pub(super) codec: &'static str,
    pub(super) rate: u32,
    pub(super) channels: usize,
    /// How many samples each channel holds.
    pub(super) samples: u64,
    /// SHA-256 of the whole file, so two recordings' sound can be compared.
    pub(super) sha256: String,
}

#[derive(Serialize)]
pub(super) struct Rate {
    pub(super) numerator: u32,
    pub(super) denominator: u32,
}

#[derive(Serialize)]
pub(super) struct Display {
    /// The display in the desktop's logical pixels; video pixels are these
    /// times `scale`.
    pub(super) logical_width: f64,
    pub(super) logical_height: f64,
    pub(super) scale: f64,
}

#[derive(Serialize)]
pub(super) struct ScriptRecord {
    pub(super) file: &'static str,
    pub(super) sha256: String,
}

#[derive(Serialize)]
pub(super) struct Mark {
    pub(super) name: String,
    pub(super) frame: u64,
    pub(super) time: f64,
    /// The frame kept as a picture, beside the video.
    pub(super) picture: String,
}

#[derive(Serialize)]
pub(super) struct Press {
    /// `primary`, `secondary` or `middle`.
    pub(super) button: &'static str,
    /// When it went down, in seconds from the first frame.
    pub(super) time: f64,
    /// When it came up again; absent when the recording ended first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) released: Option<f64>,
    /// Where the pointer's hot spot was as it went down, in video pixels.
    pub(super) at: [f64; 2],
}

/// One sound the desktop's generation asked to play, as `footage.wav` holds it.
#[derive(Clone, Serialize, PartialEq)]
pub(super) struct Sound {
    /// The event's name (`window_minimise`), or a key's typing sound
    /// (`typing_enter`).
    pub(super) event: String,
    /// The theme whose sound it is, by the name its preference stores.
    pub(super) theme: String,
    /// When it began, in seconds from the first frame.
    pub(super) time: f64,
}

#[derive(Clone, Serialize, PartialEq)]
pub(super) struct Key {
    /// What the script calls the key: the character it types, or its name
    /// (`enter`, `f4`).
    pub(super) key: String,
    /// The modifier keys held with it (`shift`, `altgr`, `ctrl`, `super`).
    pub(super) modifiers: Vec<&'static str>,
    /// When it was pressed, in seconds from the first frame.
    pub(super) time: f64,
}

#[derive(Clone, Serialize, PartialEq)]
pub(super) struct Layout {
    /// Back to front, as they are stacked.
    pub(super) windows: Vec<Window>,
    pub(super) controls: Vec<Control>,
    /// Where the text caret of the focused window is, `[x, y, width,
    /// height]` in video pixels, while it has one on the screen: where the
    /// next letter typed goes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) caret: Option<[f64; 4]>,
}

#[derive(Clone, Serialize, PartialEq)]
pub(super) struct Window {
    pub(super) id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) app: Option<String>,
    pub(super) title: String,
    /// The whole window, with the title bar and frame the desktop draws.
    pub(super) rect: Box4,
    /// The part the application draws.
    pub(super) content: Box4,
    pub(super) focused: bool,
    pub(super) maximized: bool,
}

#[derive(Clone, Serialize, PartialEq)]
pub(super) struct Control {
    /// `desktop` for the shell's own controls, otherwise the application's id.
    pub(super) source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) window: Option<u64>,
    pub(super) role: String,
    pub(super) label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) id: Option<String>,
    pub(super) enabled: bool,
    pub(super) rect: Box4,
}

#[derive(Serialize)]
pub(super) struct Frame {
    pub(super) time: f64,
    /// Where the pointer's hot spot is drawn, in video pixels.
    pub(super) pointer: [f64; 2],
    pub(super) layout: usize,
    /// SHA-256 of the frame's RGBA pixels, so two recordings can be compared
    /// frame by frame without decoding either video.
    pub(super) sha256: String,
}

impl Sidecar {
    pub(super) fn new(video: Video, display: Display, script: ScriptRecord) -> Self {
        Self {
            format: FORMAT,
            version: VERSION,
            seeddesk: SeedDesk::of_build(crate::build_id()),
            video,
            audio: None,
            display,
            script,
            pointer_hidden: false,
            theme_artwork: None,
            exact: true,
            network: None,
            incomplete: false,
            marks: Vec::new(),
            presses: Vec::new(),
            sounds: Vec::new(),
            keys: Vec::new(),
            layouts: Vec::new(),
            frames: Vec::new(),
            known: HashMap::new(),
        }
    }

    pub(super) fn layout(&mut self, layout: Layout) -> usize {
        let key = serde_json::to_string(&layout).expect("a layout serializes");
        if let Some(index) = self.known.get(&key) {
            return *index;
        }
        self.layouts.push(layout);
        self.known.insert(key, self.layouts.len() - 1);
        self.layouts.len() - 1
    }
}
