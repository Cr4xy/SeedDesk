//! The demo script a person or an agent writes: what the screen is, how the
//! desktop is set up, and what the hand does, line by line, in script time.
//! `docs/agents/reference/FOOTAGE.md` is its manual; this is its one reader.

use super::keyboard::{self, Keyboard, DEFAULT_LAYOUT};
use super::machine::{Radios, Wireless};
use seeddesk_asset_approvals::{capabilities::ThemePermission, theme_permissions::UNDER_HOME};
use std::fmt;
use std::time::Duration;

/// The built-in applications a script may launch, by the id their Start menu
/// entry launches: the list `scripts/footage.py` builds from too. A
/// repository's app is named `repository:NAME:ID` and is no part of it.
pub(super) fn adapters() -> &'static [String] {
    static ADAPTERS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    ADAPTERS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../footage/apps.json"))
            .expect("footage/apps.json is a list of app ids")
    })
}

const HOLD_FORM: &str = "write `hold for window \"TITLE\" [within DURATION]`";

const REPOSITORY_PREFIX: &str = "repository:";

/// Pinned Chrome for Testing build fetched by scripts/footage_browser.py (listed as Chromium).
/// Draws in real time off the recorder's clock, so recordings showing it are not frame-exact.
pub(super) const BROWSER: &str = "browser";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct App {
    /// The id its Start menu entry launches.
    pub(super) id: String,
    pub(super) repository: Option<String>,
}

/// The most text one `ask` carries: it reaches the Mutator in a single
/// Wayland message, which holds 4 KiB.
const MAX_CUE_TEXT: usize = 2048;
/// The most text every `chat` together hands the Mutator when it starts.
const MAX_SCENE_TEXT: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::compositor) struct Script {
    pub(super) display: Display,
    /// Appearance preferences, each a field of the person's saved
    /// preferences and the JSON value it holds.
    pub(super) appearance: Vec<(String, serde_json::Value)>,
    pub(super) apps: Vec<App>,
    pub(super) keyboard: Keyboard,
    pub(super) files: Vec<(String, String)>,
    /// Where in the home folder a copy of the checkout the recording runs
    /// from — the SeedDesk it shows — is, when the script asks for one.
    pub(super) checkout: Option<String>,
    /// The Mutator's chats when it starts, in the order its list shows them;
    /// the first is the one it shows.
    pub(super) chats: Vec<Chat>,
    /// The chats the script's hand creates with New chat, in the order it
    /// creates them: each is the next one made on its model.
    pub(super) new_chats: Vec<NewChat>,
    /// The reviews the script's hand starts with Review PR…, in the order it
    /// starts them: the names of the chats each one creates.
    pub(super) reviews: Vec<Review>,
    /// The app changes chats' work makes, in script order: `make footage`
    /// builds each changed app beside the ordinary one, numbered from 1 in
    /// this order, and a launch after the chat's Try starts that build.
    pub(super) changes: Vec<Change>,
    /// What every hand-made variation (typing rhythm, a glide's arc) is
    /// drawn from, so one script always plays the same way.
    pub(super) seed: u64,
    /// Script time the desktop runs before the first recorded frame.
    pub(super) lead_in: Duration,
    /// Where the session's wall time starts, as time since the Unix epoch,
    /// from a `clock` line; none starts it at the harness's own
    /// (`2026-01-01 12:00 UTC`).
    pub(super) clock: Option<Duration>,
    /// Whether frames are composed without the pointer, for a film to draw
    /// a larger one of its own along the path the sidecar records.
    pub(super) pointer_hidden: bool,
    /// Whether a render daemon draws the theme's whole background behind
    /// every frame (`theme_artwork.rs`); otherwise none starts.
    pub(super) theme_artwork: bool,
    /// The machine's wireless network and Bluetooth adapter, which the bar
    /// reads; none is no service, as a machine without them has.
    pub(super) radios: Radios,
    /// The edge of the display the bar stands on, as the desktop stores it
    /// (`bottom`, `left`, `top`, `right`); none is the foot of the screen.
    pub(super) bar: Option<String>,
    /// Whether the browser may reach the internet: public hosts only,
    /// through a proxy outside the test seal (`internet.rs`).
    pub(super) internet: bool,
    /// The line that turns Maintainer Mode on in the Mutator, which saves
    /// it before the window opens, as Settings' General page does; none
    /// leaves it off.
    pub(super) maintainer_mode: Option<usize>,
    /// What the merge manager did before the recording, oldest first, which
    /// the Mutator's Merge Manager page shows as its history.
    pub(super) manager: Vec<ManagerLine>,
    /// What the Test Worker Pool holds and has finished when the recording
    /// begins, in script order, which the Mutator's Test Jobs page shows.
    pub(super) pool: Vec<PoolLine>,
    /// SeedTerm's sealed shell: where it starts and what each command the
    /// hand may type prints, since a recording runs no program.
    pub(super) shell: Shell,
    /// The builds Settings' Installations page lists as saved, in script
    /// order; the page sorts them as it sorts the helper's answer.
    pub(super) saved_builds: Vec<SavedBuild>,
    pub(super) actions: Vec<Located<Action>>,
}

impl Script {
    /// Whether every frame follows from the script alone: not when a
    /// program that draws in real time is shown, or the internet answers.
    pub(super) fn exact(&self) -> bool {
        !self.internet && !self.apps.iter().any(App::external)
    }
}

impl App {
    /// Whether it is a program of the outside world, not on the recorder's
    /// clock: the browser.
    pub(super) fn external(&self) -> bool {
        self.id == BROWSER && self.repository.is_none()
    }
}

/// The shell every SeedTerm tab of a recording talks to instead of a
/// program (`apps/seedterm/src/sealed_shell.rs`): `shell` lines.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(super) struct Shell {
    /// Where in the home folder its shells start; none is the home folder.
    pub(super) directory: Option<String>,
    pub(super) commands: Vec<ShellCommand>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct ShellCommand {
    /// The command line as typed, without surrounding spaces.
    pub(super) command: String,
    /// Each line of its output and when it appears, after Enter.
    pub(super) output: Vec<ShellLine>,
    /// When the prompt returns, after Enter.
    pub(super) prompt_ms: u64,
    pub(super) line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct ShellLine {
    pub(super) at_ms: u64,
    pub(super) text: String,
}

pub(super) const SETTINGS: &str = "settings";

/// One build the Installations page of Settings lists as saved, from a
/// `saved-build` line: a build that once started cleanly, as the host's
/// saved-build helper describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavedBuild {
    /// The subject of the commit it was built from, which its row shows.
    pub(super) subject: String,
    /// When it first started cleanly, `YYYY-MM-DDTHH:MM:SSZ`.
    pub(super) started: String,
    /// When it last started, `YYYY-MM-DDTHH:MM:SSZ`; its first start unless
    /// the line names a later one.
    pub(super) last_booted: String,
    /// The commit it was built from, as its row abbreviates it.
    pub(super) commit: String,
    /// Whether SeedDesk runs it now (`current`), or runs it now because the
    /// person loaded it from the list (`loaded`).
    pub(super) standing: Option<Standing>,
    /// How its commit was accepted, as the helper names it: `gated`
    /// (`tested`), `ungated` (`untested`) or `dirty` (`local-changes`).
    pub(super) acceptance: &'static str,
    pub(super) line: usize,
}

/// A saved build SeedDesk runs now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    Current,
    Loaded,
}

const SAVED_BUILDS_KEPT: usize = seeddesk_core::saved_builds::MAX_SAVED_BUILDS;
/// The longest commit subject the page shows whole.
const MAX_SAVED_BUILD_SUBJECT: usize = 160;

pub(super) const SEEDTERM: &str = "seedterm";
/// How long a command's output takes for each line, by default: slow enough
/// to be read along as a voice speaks over it.
const SHELL_CADENCE: Duration = Duration::from_millis(300);
const SHELL_FORM: &str =
    "write `shell in PATH` or `shell \"COMMAND\" <<END [cadence DURATION]`, its output, then `END`";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Chat {
    pub(super) title: String,
    /// The key `src/agent_models.json` names the chat's model by; none is a
    /// Codex chat, or a mixed one. The Mutator reads it: this package knows
    /// no models.
    pub(super) model: Option<String>,
    /// A mixed chat: no model answers it by itself; each answer names the
    /// model that wrote it.
    pub(super) mixed: bool,
    /// Every model a mixed chat's answers name, in its messages and its
    /// `reply` lines, whose providers the Mutator then offers.
    pub(super) members: Vec<String>,
    /// The coordinator chat that started this one, by its title.
    pub(super) parent: Option<String>,
    /// A Quarantine chat's review lens, `code-review` or `security`: the
    /// Mutator shows it as a sealed review of a pull request.
    pub(super) quarantine: Option<String>,
    /// The Quarantine chat set up before this one whose review it shares,
    /// by its title, as a code review and its security lens are paired.
    pub(super) pair: Option<String>,
    pub(super) messages: Vec<Message>,
    pub(super) line: usize,
}

/// A chat the script's hand creates in the Mutator with New chat, and the
/// name the script's lines give it. Its row reads as a new chat's does.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct NewChat {
    pub(super) title: String,
    pub(super) model: String,
    pub(super) line: usize,
}

/// PR review started via "Review PR..." and "Start review", naming the Quarantine chats it creates:
/// its code-review chat and, if the security lens stays on, that lens chat.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Review {
    pub(super) code: String,
    pub(super) lens: Option<String>,
    pub(super) line: usize,
}

/// App diff made by a chat's work; make footage applies and builds it beside the ordinary app, and
/// launching after "Try this version" runs the changed build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub(super) chat: String,
    pub(super) app: String,
    pub(super) line: usize,
}

/// Pre-recording merge manager event from a manager line; Mutator's footage role replays it as
/// snapshot and event history for the Merge Manager page.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct ManagerLine {
    /// Action on chat work: landed, integrated (awaiting gate), conflict (returned to chat), queued
    /// (approved, behind gate), or gate (running build/test on integrated work).
    pub(super) did: String,
    /// The chat whose work it is, by the name the line gives it; none for
    /// `gate`.
    pub(super) chat: Option<String>,
    /// With `approve-dependency`: the release whose approval the manager
    /// holds the chat's tested work for, before it lands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) release: Option<HeldRelease>,
    pub(super) line: usize,
}

/// Dependency release awaiting user approval before landing (approve-dependency), matching
/// DependencyApprovalRelease in seeddesk_workflow::merge_manager_protocol.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct HeldRelease {
    /// `young_release` (younger than 30 days) or `unestablished_crate`.
    pub(super) kind: String,
    pub(super) name: String,
    pub(super) version: String,
    /// The SHA-256 digest of its archive, as `Cargo.lock` records it.
    pub(super) sha256: String,
    /// Why the release is on the candidate's exception list or audits.
    pub(super) reason: String,
    /// The day a young release is old enough, `YYYY-MM-DD`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) eligible_date: Option<String>,
    /// The cargo-vet criterion an unestablished crate is declared under.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) criteria: Option<String>,
}

const MANAGER_WORK: [&str; 4] = ["landed", "integrated", "conflict", "queued"];

/// Pre-recording Test Worker Pool entry from a pool line; Mutator's footage role converts these
/// into scheduler status and run history for the Test Jobs page.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct PoolLine {
    /// Entry kind: server (gate runner), run (active job), wait (queued job), done (finished run),
    /// priority (Priority chat), or side-queue (side-queue chat).
    pub(super) what: String,
    /// Whose work it is: a `chat`'s title, or `merge-manager`; none for
    /// `server` and `done`.
    pub(super) owner: Option<String>,
    /// The job, by its id in `TestJobDefinitions.json`; none for `server`,
    /// `priority` and `side-queue`.
    pub(super) job: Option<String>,
    /// The server's alias: the one a `server` line adds, or the one a job
    /// runs or ran on (`on`); none is this computer.
    pub(super) server: Option<String>,
    /// The job of the same owner a waiting job waits for (`after`).
    pub(super) after: Option<String>,
    pub(super) passed: Option<bool>,
    /// How long a running job has run (`for`), or how long a finished run
    /// took (`took`), in milliseconds.
    pub(super) millis: Option<u64>,
    pub(super) line: usize,
}

const POOL_MANAGER: &str = "merge-manager";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Message {
    /// `you`, the person, or `agent`.
    pub(super) from: String,
    /// In a mixed chat, the key of the model that wrote an agent's message.
    pub(super) model: Option<String>,
    pub(super) text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Display {
    pub(super) width: u16,
    pub(super) height: u16,
    pub(super) refresh_hz: u16,
    pub(super) scale_percent: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Located<T> {
    pub(super) line: usize,
    pub(super) item: T,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Action {
    Wait(Duration),
    WaitFor {
        target: Target,
        within: Duration,
    },
    Mark(String),
    Key(KeyChord),
    /// A key held down for `held`, frames going on meanwhile.
    HoldKey {
        chord: KeyChord,
        held: Duration,
    },
    Type {
        text: String,
        cadence: Duration,
    },
    Open {
        label: String,
    },
    Glide {
        target: Target,
        over: Option<Duration>,
        ease: Ease,
    },
    Jump(Target),
    Click {
        target: Option<Target>,
        button: Button,
        count: u8,
    },
    Drag {
        target: Target,
        over: Option<Duration>,
        ease: Ease,
    },
    Press(Button),
    Release(Button),
    /// The wheel turned where the pointer is, a notch at a time spread over
    /// `over`: down for positive `notches`.
    Scroll {
        notches: i32,
        over: Duration,
    },
    /// The person's message appears in a Mutator chat, as sent, and its
    /// agent starts working.
    Ask {
        chat: String,
        text: String,
    },
    /// The agent's answer streams into a Mutator chat a word at a time, and
    /// the agent is done.
    Reply {
        chat: String,
        text: String,
        cadence: Duration,
        /// In a mixed chat, the key of the model that answers.
        model: Option<String>,
    },
    /// The chat's agent says what it is doing in a progress line: a new
    /// line, or with `update` the newest one's text again.
    Progress {
        chat: String,
        text: String,
        update: bool,
    },
    /// What the chat's header offers from now on, as its host offers it
    /// once the gate accepted the chat's work.
    Offer {
        chat: String,
        offer: Offer,
    },
    Gate {
        chat: String,
        gate: Gate,
    },
    Queued {
        chat: String,
    },
    /// The Merge Manager landed the chat's work on canonical; with
    /// `restart`, SeedDesk runs it only after Restart SeedDesk.
    Landed {
        chat: String,
        restart: bool,
    },
    /// A review the hand started with Review PR… ends as a host reports a
    /// finished one: the Quarantine chat `review-pr` calls `chat` shows the
    /// fixture's blocked network attempts and finished review.
    FinishReview {
        chat: String,
    },
    /// The appearance changes as Settings changes it: each field of the
    /// saved preferences and the JSON value it now holds.
    Appearance(Vec<(String, serde_json::Value)>),
    Bluetooth(bool),
    /// Grants chat Take Over control of window with badge tint 0..=7; the agent's own pointer and
    /// keyboard drive the window while the person's pointer stays independent.
    TakeOver {
        chat: String,
        window: Target,
        tint: u8,
    },
    /// The agent's pointer moves to `target`, inside the window it controls.
    AgentGlide {
        target: Target,
        over: Option<Duration>,
    },
    AgentClick {
        target: Option<Target>,
    },
    AgentKey(KeyChord),
    AgentType {
        text: String,
        cadence: Duration,
    },
    /// The agent turns its own mouse wheel `notches` (down when positive)
    /// where its pointer is, spread evenly over `over`.
    AgentScroll {
        notches: i32,
        over: Duration,
    },
    /// The hand clicks into the controlled window — at `target`, or where it
    /// is — and so takes input back: the agent's pauses.
    TakeBack {
        target: Option<Target>,
    },
    /// The person presses Resume: the agent's input goes on.
    Resume {
        chat: String,
    },
    /// Frames go on, never ahead of real time, until a window's title holds
    /// `title`: what a program off the recorder's clock shows (the browser
    /// loading a page) arrives when the outside world sends it.
    HoldFor {
        title: String,
        within: Duration,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Offer {
    /// The gate accepted the work: Try this version.
    Try,
    /// The work's preview is loaded: Approve & merge.
    Approve,
    /// The gate accepted work that changes SeedDesk's stable boundary, which
    /// no preview can show: Merge untested, the status line naming the
    /// first stable file it changes, when the script names one.
    Untested(Option<String>),
    Nothing,
}

impl Offer {
    /// How the Mutator's footage role reads it.
    pub(super) fn word(&self) -> &'static str {
        match self {
            Offer::Try => "try",
            Offer::Approve => "approve",
            Offer::Untested(_) => "untested",
            Offer::Nothing => "none",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gate {
    /// It runs: started by the first such line, its jobs moved on by a
    /// later one.
    Running(Option<GateJobs>),
    Passed,
    Failed,
}

impl Gate {
    /// How the Mutator's footage role reads it.
    pub(super) fn word(self) -> &'static str {
        match self {
            Gate::Running(_) => "running",
            Gate::Passed => "passed",
            Gate::Failed => "failed",
        }
    }
}

/// How far a running gate has got through its Test Jobs: `passed` of the
/// `total` it runs have passed, and `running` of the rest run now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GateJobs {
    pub(super) passed: u32,
    pub(super) total: u32,
    pub(super) running: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Button {
    Primary,
    Secondary,
    Middle,
}

/// One key, with the modifiers held while it is pressed. Keys are named by
/// what is printed on them (`a`, `7`, `enter`, `f4`) and held modifiers are
/// `ctrl`, `shift`, `alt` and `super`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KeyChord {
    pub(super) modifiers: Vec<u32>,
    pub(super) key: u32,
    pub(super) spelled: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    /// A point in the desktop's logical pixels.
    Point { x: f64, y: f64 },
    /// The middle of a control the inventory names, optionally only one
    /// shown by the application `within` names (its id) or in the window
    /// whose title it is.
    Control {
        role: String,
        label: String,
        within: Option<String>,
        offset: (f64, f64),
    },
    /// The middle of the window with this title, or, `containing`, the
    /// one window whose title holds it (a browser's title names its page).
    Window {
        title: String,
        offset: (f64, f64),
        containing: bool,
    },
}

/// How a glide accelerates: a CSS-style cubic Bézier from (0,0) to (1,1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ease {
    pub(super) x1: f64,
    pub(super) y1: f64,
    pub(super) x2: f64,
    pub(super) y2: f64,
}

impl Ease {
    pub(super) const LINEAR: Self = Self::bezier(0.0, 0.0, 1.0, 1.0);
    /// The default: a hand starting gently, moving, and settling.
    pub(super) const IN_OUT: Self = Self::bezier(0.45, 0.0, 0.25, 1.0);
    pub(super) const IN: Self = Self::bezier(0.42, 0.0, 1.0, 1.0);
    pub(super) const OUT: Self = Self::bezier(0.0, 0.0, 0.25, 1.0);

    pub(super) const fn bezier(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        Self { x1, y1, x2, y2 }
    }

    pub(super) fn at(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        if t == 0.0 || t == 1.0 {
            return t;
        }
        let curve = |a: f64, b: f64, s: f64| {
            let r = 1.0 - s;
            3.0 * r * r * s * a + 3.0 * r * s * s * b + s * s * s
        };
        // The curve's x is monotonic for x1, x2 in [0, 1]: bisect for the
        // parameter whose x is `t`, which is exact to well below a pixel.
        let (mut low, mut high) = (0.0_f64, 1.0_f64);
        for _ in 0..64 {
            let middle = (low + high) / 2.0;
            if curve(self.x1, self.x2, middle) < t {
                low = middle;
            } else {
                high = middle;
            }
        }
        curve(self.y1, self.y2, (low + high) / 2.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::compositor) struct ScriptError {
    pub(super) line: usize,
    pub(super) message: String,
}

impl fmt::Display for ScriptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ScriptError {}

type Parsed<T> = Result<T, String>;

fn plain_home_path(path: &str) -> bool {
    !path.starts_with('/') && !path.split('/').any(|part| part == ".." || part.is_empty())
}

/// Older scripts described the inputs to a shipped effect. Check their
/// spelling and coverage for replay, but never write a permission file.
fn legacy_theme_permission(
    seen: &mut std::collections::BTreeSet<(String, ThemePermission)>,
    words: &[String],
) -> Parsed<()> {
    use crate::desktop_protocol::DesktopThemeOperation as Op;
    use ThemePermission as Right;
    let [name, right] = words else {
        return Err("write `theme-permission NAME RIGHT`".into());
    };
    let permission: ThemePermission =
        serde_json::from_value(serde_json::Value::String(right.clone()))
            .map_err(|_| format!("unknown theme permission `{right}`"))?;
    let supported = crate::compositor::application_repository_listing::built_in_effects(name)
        .is_some_and(|effects| {
            let ops = effects
                .desktop
                .as_deref()
                .map_or(&[][..], |desktop| desktop.operations.as_slice());
            let bundle = effects
                .bundle
                .map(|mode| mode.permissions())
                .unwrap_or_default();
            match permission {
                Right::ReactToWindows => ops.contains(&Op::ReactToWindows),
                Right::LinkControls => ops.contains(&Op::LinkControls),
                Right::DeformWindows => ops.contains(&Op::DeformWindows),
                Right::ReadPointer => ops.contains(&Op::ReadPointer) || bundle.read_pointer,
                Right::ReadScreen => bundle.read_screen,
                Right::RunModule => bundle.run_module,
                Right::DrawOverlay => bundle.draw_overlay,
            }
        });
    if !supported {
        return Err(format!("no built-in theme `{name}` uses `{right}`"));
    }
    if !seen.insert((name.clone(), permission)) {
        return Err(format!("`{right}` is already listed for `{name}`"));
    }
    Ok(())
}

pub(in crate::compositor) fn parse(text: &str) -> Result<Script, ScriptError> {
    let mut display = None;
    let mut keyboard_named = false;
    let mut legacy = std::collections::BTreeSet::new();
    let mut script = Script {
        display: Display {
            width: 0,
            height: 0,
            refresh_hz: 0,
            scale_percent: 100,
        },
        appearance: Vec::new(),
        apps: Vec::new(),
        keyboard: Keyboard::of(DEFAULT_LAYOUT, "")
            .map_err(|message| ScriptError { line: 1, message })?,
        files: Vec::new(),
        checkout: None,
        chats: Vec::new(),
        new_chats: Vec::new(),
        reviews: Vec::new(),
        changes: Vec::new(),
        seed: 1,
        lead_in: Duration::from_secs(1),
        clock: None,
        pointer_hidden: false,
        theme_artwork: false,
        radios: Radios::default(),
        bar: None,
        internet: false,
        maintainer_mode: None,
        manager: Vec::new(),
        pool: Vec::new(),
        shell: Shell::default(),
        saved_builds: Vec::new(),
        actions: Vec::new(),
    };
    let mut limited = false;
    let mut lines = text.lines().enumerate();
    while let Some((index, raw)) = lines.next() {
        let line = index + 1;
        let fail = |message: String| ScriptError { line, message };
        let words = split(raw).map_err(fail)?;
        let Some((first, rest)) = words.split_first() else {
            continue;
        };
        let setup = |name: &str| -> Result<(), ScriptError> {
            if script.actions.is_empty() {
                Ok(())
            } else {
                Err(fail(format!(
                    "`{name}` sets the scene up and belongs before the first action"
                )))
            }
        };
        match first.as_str() {
            "display" => {
                setup("display")?;
                if display.is_some() {
                    return Err(fail("the display is described once".into()));
                }
                display = Some(parse_display(rest).map_err(fail)?);
            }
            "seed" => {
                setup("seed")?;
                script.seed = one(rest, "seed NUMBER")
                    .and_then(|word| number::<u64>(word))
                    .map_err(fail)?;
            }
            "lead-in" => {
                setup("lead-in")?;
                script.lead_in = one(rest, "lead-in DURATION")
                    .and_then(|word| duration(word))
                    .map_err(fail)?;
            }
            "time-limit" => {
                setup("time-limit")?;
                // How long the recording may take in real time: `make
                // footage` asks the pool for that long instead of its usual
                // hour (`scripts/footage.py`); the recorder only checks it.
                if limited {
                    return Err(fail("the recording's time limit is set once".into()));
                }
                one(rest, "time-limit HOURSh or time-limit MINUTESmin")
                    .and_then(|word| time_limit(word))
                    .map_err(fail)?;
                limited = true;
            }
            "clock" => {
                setup("clock")?;
                if script.clock.is_some() {
                    return Err(fail("the session's clock is set once".into()));
                }
                script.clock = Some(
                    one(rest, "clock YYYY-MM-DDTHH:MM:SSZ")
                        .and_then(|word| parse_clock(word))
                        .map_err(fail)?,
                );
            }
            "internet" => {
                setup("internet")?;
                if !rest.is_empty() {
                    return Err(fail("`internet` takes nothing".into()));
                }
                script.internet = true;
            }
            "maintainer-mode" => {
                setup("maintainer-mode")?;
                if !rest.is_empty() {
                    return Err(fail("`maintainer-mode` takes nothing".into()));
                }
                script.maintainer_mode = Some(line);
            }
            "manager" => {
                setup("manager")?;
                script
                    .manager
                    .push(parse_manager(rest, &script.manager, line).map_err(fail)?);
            }
            "pool" => {
                setup("pool")?;
                script
                    .pool
                    .push(parse_pool(rest, &script.pool, line).map_err(fail)?);
            }
            "pointer" => {
                setup("pointer")?;
                script.pointer_hidden =
                    match one(rest, "pointer hidden|shown").map_err(fail)?.as_str() {
                        "hidden" => true,
                        "shown" => false,
                        other => {
                            return Err(fail(format!(
                                "the pointer is `hidden` or `shown`, not `{other}`"
                            )))
                        }
                    };
            }
            "theme-artwork" => {
                setup("theme-artwork")?;
                match one(rest, "theme-artwork full").map_err(fail)?.as_str() {
                    "full" => script.theme_artwork = true,
                    other => return Err(fail(format!("theme artwork is `full`, not `{other}`"))),
                }
            }
            "saved-build" => {
                setup("saved-build")?;
                let saved_build =
                    parse_saved_build(rest, &script.saved_builds, line).map_err(fail)?;
                script.saved_builds.push(saved_build);
            }
            "wifi" => {
                setup("wifi")?;
                if script.radios.wireless.is_some() {
                    return Err(fail("the wireless network is named once".into()));
                }
                script.radios.wireless = Some(parse_wifi(rest).map_err(fail)?);
            }
            "bluetooth" => {
                let on = one(rest, "bluetooth on|off")
                    .and_then(|word| switch(word))
                    .map_err(fail)?;
                if script.actions.is_empty() {
                    if script.radios.bluetooth.is_some() {
                        return Err(fail("the Bluetooth adapter is set up once".into()));
                    }
                    script.radios.bluetooth = Some(on);
                } else if script.radios.bluetooth.is_none() {
                    return Err(fail(
                        "the machine has no Bluetooth adapter to switch: \
                         give it one with `bluetooth on|off` before the first action"
                            .into(),
                    ));
                } else {
                    script.actions.push(Located {
                        line,
                        item: Action::Bluetooth(on),
                    });
                }
            }
            "bar" => {
                setup("bar")?;
                if script.bar.is_some() {
                    return Err(fail("the bar's edge is named once".into()));
                }
                let edge = one(rest, "bar bottom|left|top|right").map_err(fail)?;
                if !["bottom", "left", "top", "right"].contains(&edge.as_str()) {
                    return Err(fail(format!(
                        "the bar stands on the `bottom`, `left`, `top` or `right` edge, not `{edge}`"
                    )));
                }
                script.bar = Some(edge.clone());
            }
            "theme-permission" => {
                setup("theme-permission")?;
                legacy_theme_permission(&mut legacy, rest).map_err(fail)?;
            }
            "theme" | "text-size" | "high-contrast" | "reduced-motion" | "appearance" => {
                // The appearance the desktop starts with, before the first
                // action; after it, a change made as Settings makes one.
                let choice = parse_appearance(first, rest).map_err(fail)?;
                if script.actions.is_empty() {
                    script.appearance.push(choice);
                } else {
                    script.actions.push(Located {
                        line,
                        item: Action::Appearance(vec![choice]),
                    });
                }
            }
            "app" => {
                setup("app")?;
                for word in rest {
                    let app = parse_app(word).map_err(fail)?;
                    if script.apps.contains(&app) {
                        continue;
                    }
                    if script.apps.iter().any(|known| known.id == app.id) {
                        return Err(fail(format!(
                            "two apps called {} cannot be told apart by their windows",
                            app.id
                        )));
                    }
                    script.apps.push(app);
                }
            }
            "keyboard" => {
                setup("keyboard")?;
                if keyboard_named {
                    return Err(fail("the keyboard is named once".into()));
                }
                keyboard_named = true;
                let (layout, variant) = match rest {
                    [layout] => (layout.as_str(), ""),
                    [layout, variant] => (layout.as_str(), variant.as_str()),
                    _ => return Err(fail("write `keyboard LAYOUT [VARIANT]`".into())),
                };
                script.keyboard = Keyboard::of(layout, variant).map_err(fail)?;
            }
            "file" => {
                setup("file")?;
                let [path, marker] = rest else {
                    return Err(fail(
                        "write `file PATH <<END`, the contents, then `END`".into(),
                    ));
                };
                let Some(end) = marker.strip_prefix("<<").filter(|end| !end.is_empty()) else {
                    return Err(fail(
                        "write `file PATH <<END`, the contents, then `END`".into(),
                    ));
                };
                if !plain_home_path(path) {
                    return Err(fail(format!(
                        "{path} is not a plain path inside the home folder"
                    )));
                }
                if path
                    .split('/')
                    .filter(|part| *part != ".")
                    .eq(UNDER_HOME.split('/'))
                {
                    return Err(fail("scripts cannot write theme decisions".into()));
                }
                let mut contents = String::new();
                loop {
                    let Some((_, body)) = lines.next() else {
                        return Err(fail(format!("the file's contents never reach `{end}`")));
                    };
                    if body.trim_end() == end {
                        break;
                    }
                    contents.push_str(body);
                    contents.push('\n');
                }
                script.files.push((path.clone(), contents));
            }
            "shell" => {
                setup("shell")?;
                match rest {
                    [word, path] if word == "in" => {
                        if !plain_home_path(path) {
                            return Err(fail(format!(
                                "{path} is not a plain path inside the home folder"
                            )));
                        }
                        if script.shell.directory.replace(path.clone()).is_some() {
                            return Err(fail("the shell starts in one folder".into()));
                        }
                    }
                    [command, marker, options @ ..] => {
                        let Some(end) = marker.strip_prefix("<<").filter(|end| !end.is_empty())
                        else {
                            return Err(fail(SHELL_FORM.into()));
                        };
                        let end = end.to_owned();
                        let mut body = Vec::new();
                        loop {
                            let Some((_, text)) = lines.next() else {
                                return Err(fail(format!(
                                    "the command's output never reaches `{end}`"
                                )));
                            };
                            if text.trim_end() == end {
                                break;
                            }
                            body.push(text.to_owned());
                        }
                        let command =
                            parse_shell_command(command, &body, options, line, &script.shell)
                                .map_err(fail)?;
                        script.shell.commands.push(command);
                    }
                    _ => return Err(fail(SHELL_FORM.into())),
                }
            }
            "checkout" => {
                setup("checkout")?;
                let [path] = rest else {
                    return Err(fail("write `checkout PATH`".into()));
                };
                if !plain_home_path(path) {
                    return Err(fail(format!(
                        "{path} is not a plain path inside the home folder"
                    )));
                }
                if script.checkout.replace(path.clone()).is_some() {
                    return Err(fail("the checkout is copied once".into()));
                }
            }
            "chat" => {
                setup("chat")?;
                let form =
                    "write `chat \"TITLE\" [model KEY | mixed] [parent \"COORDINATOR\"] \
                     [quarantine code-review|security [pair \"OTHER\"]] <<END`, its messages, then `END`";
                let Some((title, rest)) = rest.split_first() else {
                    return Err(fail(form.into()));
                };
                let Some((marker, options)) = rest.split_last() else {
                    return Err(fail(form.into()));
                };
                let (mut model, mut mixed, mut parent) = (None, false, None);
                let (mut quarantine, mut pair) = (None, None);
                let mut options = options.iter();
                while let Some(option) = options.next() {
                    match option.as_str() {
                        "model" if model.is_none() && !mixed => {
                            model = Some(options.next().ok_or_else(|| fail(form.into()))?.clone());
                        }
                        "mixed" if model.is_none() && !mixed => mixed = true,
                        "parent" if parent.is_none() => {
                            let coordinator = options.next().ok_or_else(|| fail(form.into()))?;
                            if !script.chats.iter().any(|chat| &chat.title == coordinator) {
                                return Err(fail(format!(
                                    "a chat's coordinator is a `chat` set up before it, and none is called {coordinator:?}"
                                )));
                            }
                            parent = Some(coordinator.clone());
                        }
                        "quarantine" if quarantine.is_none() => {
                            let lens = options.next().ok_or_else(|| fail(form.into()))?;
                            if !matches!(lens.as_str(), "code-review" | "security") {
                                return Err(fail(format!(
                                    "a Quarantine chat's lens is `code-review` or `security`, not {lens:?}"
                                )));
                            }
                            quarantine = Some(lens.clone());
                        }
                        "pair" if pair.is_none() => {
                            let other = options.next().ok_or_else(|| fail(form.into()))?;
                            let paired = |chat: &Chat| {
                                chat.title == *other || chat.pair.as_ref() == Some(other)
                            };
                            match script.chats.iter().find(|chat| &chat.title == other) {
                                Some(chat) if chat.quarantine.is_some() && chat.pair.is_none() => {}
                                _ => {
                                    return Err(fail(format!(
                                        "a pair is a Quarantine `chat` set up before it, unpaired, and none such is called {other:?}"
                                    )))
                                }
                            }
                            if script.chats.iter().filter(|chat| paired(chat)).count() > 1 {
                                return Err(fail(format!("{other:?} is paired already")));
                            }
                            pair = Some(other.clone());
                        }
                        _ => return Err(fail(form.into())),
                    }
                }
                let Some(end) = marker.strip_prefix("<<").filter(|end| !end.is_empty()) else {
                    return Err(fail(form.into()));
                };
                // A Quarantine chat reviews alone on one model: nobody
                // started it, and a pair shares one review.
                if quarantine.is_some() && (mixed || parent.is_some()) {
                    return Err(fail(
                        "a Quarantine chat runs on one model and no coordinator starts it".into(),
                    ));
                }
                if pair.is_some() && quarantine.is_none() {
                    return Err(fail("only a Quarantine chat is paired".into()));
                }
                if titled(&script, title) {
                    return Err(fail(format!("a chat is already called {title:?}")));
                }
                let mut messages: Vec<Message> = Vec::new();
                loop {
                    let Some((index, body)) = lines.next() else {
                        return Err(fail(format!("the chat's messages never reach `{end}`")));
                    };
                    if body.trim_end() == end {
                        break;
                    }
                    let from = body
                        .strip_prefix("you:")
                        .map(|text| ("you", None, text))
                        .or_else(|| {
                            body.strip_prefix("agent:")
                                .map(|text| ("agent", None, text))
                        })
                        .or_else(|| {
                            let (key, text) = body.strip_prefix("agent ")?.split_once(':')?;
                            let key = key.trim();
                            (!key.is_empty() && !key.contains(char::is_whitespace))
                                .then(|| ("agent", Some(key.to_owned()), text))
                        });
                    let at = |message: &str| ScriptError {
                        line: index + 1,
                        message: message.into(),
                    };
                    match (from, messages.last_mut()) {
                        (Some(("agent", None, _)), _) if mixed => {
                            return Err(at("a mixed chat's answer names its model: `agent KEY: …`"))
                        }
                        (Some((_, Some(_), _)), _) if !mixed => {
                            return Err(at("only a mixed chat's answers name their model"))
                        }
                        (Some((from, model, text)), _) => messages.push(Message {
                            from: from.to_owned(),
                            model,
                            text: text.trim().to_owned(),
                        }),
                        (None, Some(message)) => {
                            message.text.push('\n');
                            message.text.push_str(body.trim_end());
                        }
                        (None, None) => {
                            return Err(at("a chat's message begins `you:` or `agent:`"));
                        }
                    }
                }
                let members = messages
                    .iter()
                    .filter_map(|message| message.model.clone())
                    .fold(Vec::new(), |mut members: Vec<String>, model| {
                        if !members.contains(&model) {
                            members.push(model);
                        }
                        members
                    });
                script.chats.push(Chat {
                    title: title.clone(),
                    model,
                    mixed,
                    members,
                    parent,
                    quarantine,
                    pair,
                    messages,
                    line,
                });
                let scene: usize = script
                    .chats
                    .iter()
                    .flat_map(|chat| &chat.messages)
                    .map(|message| message.text.len())
                    .sum();
                if scene > MAX_SCENE_TEXT {
                    return Err(fail(format!(
                        "the chats hold more than {} KiB of text together",
                        MAX_SCENE_TEXT / 1024
                    )));
                }
            }
            "new-chat" => {
                setup("new-chat")?;
                let [title, word, model] = rest else {
                    return Err(fail("write `new-chat \"TITLE\" model KEY`".into()));
                };
                if word != "model" {
                    return Err(fail("write `new-chat \"TITLE\" model KEY`".into()));
                }
                if titled(&script, title) {
                    return Err(fail(format!("a chat is already called {title:?}")));
                }
                script.new_chats.push(NewChat {
                    title: title.clone(),
                    model: model.clone(),
                    line,
                });
            }
            "review-pr" => {
                setup("review-pr")?;
                let form = "write `review-pr \"CODE REVIEW\"` or `review-pr \"CODE REVIEW\" lens \"SECURITY LENS\"`";
                let (code, lens) = match rest {
                    [code] => (code, None),
                    [code, word, lens] if word == "lens" => (code, Some(lens)),
                    _ => return Err(fail(form.into())),
                };
                if lens == Some(code) {
                    return Err(fail("a review's two chats have two names".into()));
                }
                if let Some(title) = std::iter::once(code)
                    .chain(lens)
                    .find(|title| titled(&script, title))
                {
                    return Err(fail(format!("a chat is already called {title:?}")));
                }
                script.reviews.push(Review {
                    code: code.clone(),
                    lens: lens.cloned(),
                    line,
                });
            }
            "change" => {
                setup("change")?;
                let form = "write `change \"CHAT\" APP <<END`, the diff, then `END`";
                let [chat, app, marker] = rest else {
                    return Err(fail(form.into()));
                };
                let Some(end) = marker.strip_prefix("<<").filter(|end| !end.is_empty()) else {
                    return Err(fail(form.into()));
                };
                let mut diff = String::new();
                loop {
                    let Some((_, body)) = lines.next() else {
                        return Err(fail(format!("the change's diff never reaches `{end}`")));
                    };
                    if body.trim_end() == end {
                        break;
                    }
                    diff.push_str(body);
                    diff.push('\n');
                }
                if !diff.lines().any(|body| body.starts_with("@@")) {
                    return Err(fail(
                        "a change holds a unified diff of the app's files, \
                         as `git diff --relative` in its directory writes it"
                            .into(),
                    ));
                }
                if script
                    .changes
                    .iter()
                    .any(|change| &change.chat == chat && &change.app == app)
                {
                    return Err(fail(format!("{chat:?} already changes {app}")));
                }
                script.changes.push(Change {
                    chat: chat.clone(),
                    app: app.clone(),
                    line,
                });
            }
            "reply" if rest.get(1).is_some_and(|word| word.starts_with("<<")) => {
                let Some(end) = rest[1].strip_prefix("<<").filter(|end| !end.is_empty()) else {
                    return Err(fail(
                        "write `reply \"CHAT\" <<END`, the answer, then `END`".into(),
                    ));
                };
                let end = end.to_owned();
                let mut lines_of = Vec::new();
                loop {
                    let Some((_, body)) = lines.next() else {
                        return Err(fail(format!("the reply never reaches `{end}`")));
                    };
                    if body.trim_end() == end {
                        break;
                    }
                    lines_of.push(body.trim_end());
                }
                let mut words = vec![rest[0].clone(), lines_of.join("\n")];
                words.extend(rest[2..].iter().cloned());
                let action = parse_action(first, &words, &script.keyboard).map_err(fail)?;
                script.actions.push(Located { line, item: action });
            }
            _ => {
                let action = parse_action(first, rest, &script.keyboard).map_err(fail)?;
                script.actions.push(Located { line, item: action });
            }
        }
    }
    script.display = display.ok_or(ScriptError {
        line: 1,
        message: "the script names its display: `display 1920x1080@60`".into(),
    })?;
    let seedterm = script
        .apps
        .iter()
        .any(|app| app.repository.is_none() && app.id == SEEDTERM);
    if let Some(line) = script
        .shell
        .commands
        .first()
        .map(|command| command.line)
        .filter(|_| !seedterm)
    {
        return Err(ScriptError {
            line,
            message: "a `shell` line sets up SeedTerm's shell: declare `app seedterm`".into(),
        });
    }
    let settings = script
        .apps
        .iter()
        .any(|app| app.repository.is_none() && app.id == SETTINGS);
    if let Some(line) = script
        .saved_builds
        .first()
        .map(|saved_build| saved_build.line)
        .filter(|_| !settings)
    {
        return Err(ScriptError {
            line,
            message: "a `saved-build` line is listed by Settings' Installations page: \
                      declare `app settings`"
                .into(),
        });
    }
    let mutator = script
        .apps
        .iter()
        .any(|app| app.repository.is_none() && app.id == "mutator");
    // Taken out while they are read, so that a mixed chat's members can grow.
    let actions = std::mem::take(&mut script.actions);
    // The chats whose gate runs at each line, in the order they started.
    let mut gates_running: Vec<String> = Vec::new();
    for action in &actions {
        let (Action::Ask { chat, .. }
        | Action::Reply { chat, .. }
        | Action::Progress { chat, .. }
        | Action::Offer { chat, .. }
        | Action::Gate { chat, .. }
        | Action::Queued { chat }
        | Action::Landed { chat, .. }
        | Action::FinishReview { chat }) = &action.item
        else {
            continue;
        };
        if !mutator {
            return Err(ScriptError {
                line: action.line,
                message: "a Mutator chat answers only in a script with `app mutator`".into(),
            });
        }
        if !titled(&script, chat) {
            return Err(ScriptError {
                line: action.line,
                message: format!("no `chat`, `new-chat` or `review-pr` sets up {chat:?}"),
            });
        }
        // A gate ends only once it ran: its start is what its time and
        // jobs are counted from.
        match &action.item {
            Action::Gate {
                gate: Gate::Running(_),
                ..
            } => {
                if !gates_running.contains(chat) {
                    gates_running.push(chat.clone());
                }
            }
            Action::Gate { gate, .. } => {
                let Some(position) = gates_running.iter().position(|running| running == chat)
                else {
                    return Err(ScriptError {
                        line: action.line,
                        message: format!(
                            "no gate of {chat:?} runs for `gate {:?} {}` to end: `gate {chat:?} running` starts one",
                            chat,
                            gate.word()
                        ),
                    });
                };
                gates_running.remove(position);
            }
            _ => {}
        }
        if matches!(action.item, Action::FinishReview { .. })
            && !script
                .reviews
                .iter()
                .any(|review| &review.code == chat || review.lens.as_ref() == Some(chat))
        {
            return Err(ScriptError {
                line: action.line,
                message: format!(
                    "`finish-review` ends a review the hand starts, and no `review-pr` names {chat:?}"
                ),
            });
        }
        // A mixed chat's answer names the model that writes it, and only a
        // mixed chat's does; the model joins the chat's members.
        if let Action::Reply { model, .. } = &action.item {
            let mixed = script
                .chats
                .iter_mut()
                .find(|set| &set.title == chat)
                .filter(|set| set.mixed);
            match (mixed, model) {
                (Some(set), Some(model)) => {
                    if !set.members.contains(model) {
                        set.members.push(model.clone());
                    }
                }
                (Some(_), None) => {
                    return Err(ScriptError {
                        line: action.line,
                        message: format!("{chat:?} is a mixed chat: its `reply` names the model that answers, `model KEY`"),
                    })
                }
                (None, Some(_)) => {
                    return Err(ScriptError {
                        line: action.line,
                        message: format!("only a mixed chat's `reply` names a model, and {chat:?} is none"),
                    })
                }
                (None, None) => {}
            }
        }
    }
    if let Some(held) = actions
        .iter()
        .find(|action| matches!(action.item, Action::HoldFor { .. }))
    {
        if !script.apps.iter().any(App::external) {
            return Err(ScriptError {
                line: held.line,
                message: format!(
                    "`hold for` waits for a program off the recorder's clock: declare `app {BROWSER}`"
                ),
            });
        }
    }
    script.actions = actions;
    for change in &script.changes {
        let fail = |message: String| ScriptError {
            line: change.line,
            message,
        };
        if !mutator {
            return Err(fail(
                "a change is a Mutator chat's work: declare `app mutator`".into(),
            ));
        }
        if !titled(&script, &change.chat) {
            return Err(fail(format!(
                "no `chat`, `new-chat` or `review-pr` sets up {:?}",
                change.chat
            )));
        }
        if !script.apps.iter().any(|app| {
            app.repository.is_none()
                && !app.external()
                && app.id == change.app
                && app.id != "mutator"
        }) {
            return Err(fail(format!(
                "a change changes one of SeedDesk's own apps the script declares with `app`, \
                 and {} is none",
                change.app
            )));
        }
    }
    if let Some(line) = script.maintainer_mode.filter(|_| !mutator) {
        return Err(ScriptError {
            line,
            message: "Maintainer Mode is the Mutator's: declare `app mutator`".into(),
        });
    }
    if let Some(first) = script.manager.first().filter(|_| !mutator) {
        return Err(ScriptError {
            line: first.line,
            message: "the merge manager's history is the Mutator's: declare `app mutator`".into(),
        });
    }
    if let Some(integrated) = script.manager.iter().rfind(|done| done.did == "integrated") {
        if !script.manager.iter().any(|done| done.did == "gate") {
            return Err(ScriptError {
                line: integrated.line,
                message: "the manager builds and tests what it integrated at once: \
                          end its history with `manager gate`"
                    .into(),
            });
        }
    }
    check_pool(&script, mutator)?;
    if let Some(review) = script.reviews.first() {
        let fail = |message: &str| ScriptError {
            line: review.line,
            message: message.into(),
        };
        if !mutator {
            return Err(fail("Review PR… is the Mutator's: declare `app mutator`"));
        }
        if script.maintainer_mode.is_none() {
            return Err(fail(
                "Review PR… is a maintainer's button: declare `maintainer-mode`",
            ));
        }
        if script.chats.is_empty() && script.new_chats.is_empty() {
            return Err(fail(
                "Review PR… offers the models of the providers the script's chats run on: \
                 set up a `chat` or `new-chat`",
            ));
        }
    }
    if !mutator && !(script.chats.is_empty() && script.new_chats.is_empty()) {
        return Err(ScriptError {
            line: 1,
            message: "a `chat` belongs to the Mutator: declare `app mutator`".into(),
        });
    }
    Ok(script)
}

/// Parses a `shell "COMMAND" <<END` block: each line prints one `cadence` after the previous
/// (`\wait DURATION` overrides the delay), and the prompt returns one `cadence` after the last
/// line.
fn parse_shell_command(
    command: &str,
    body: &[String],
    options: &[String],
    line: usize,
    shell: &Shell,
) -> Parsed<ShellCommand> {
    let command = command.trim();
    if command.is_empty() || command.contains(['\n', '\r']) {
        return Err("a shell command is one line of text".into());
    }
    if command == "cd" || command.starts_with("cd ") || command == "exit" {
        return Err(format!(
            "`{command}` is the shell's own and prints nothing of the script's"
        ));
    }
    if shell.commands.iter().any(|known| known.command == command) {
        return Err(format!("the output of `{command}` is given once"));
    }
    let mut cadence = SHELL_CADENCE;
    options_of(options, |name, value| match name {
        "cadence" => {
            cadence = duration(value)?;
            Ok(())
        }
        other => Err(format!("a shell command takes `cadence`, not `{other}`")),
    })?;
    let mut at = Duration::ZERO;
    let mut output = Vec::new();
    for text in body {
        if let Some(pause) = text.trim_end().strip_prefix("\\wait ") {
            at += duration(pause.trim())?;
            continue;
        }
        at += cadence;
        output.push(ShellLine {
            at_ms: millis(at),
            text: text.clone(),
        });
    }
    Ok(ShellCommand {
        command: command.to_owned(),
        output,
        prompt_ms: millis(at + cadence),
        line,
    })
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn parse_app(word: &str) -> Parsed<App> {
    let Some(named) = word.strip_prefix(REPOSITORY_PREFIX) else {
        if word != BROWSER && !adapters().iter().any(|adapter| adapter == word) {
            return Err(format!(
                "no adapter starts {word}; the recorder starts {}, the browser as `{BROWSER}`, \
                 and an app of an asset repository as `repository:NAME:ID`",
                adapters().join(", ")
            ));
        }
        return Ok(App {
            id: word.to_owned(),
            repository: None,
        });
    };
    let plain = |name: &str| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match named.split_once(':') {
        Some((repository, id)) if plain(repository) && plain(id) => {
            if adapters().iter().any(|adapter| adapter == id) {
                return Err(format!("{id} is one of SeedDesk's own apps"));
            }
            Ok(App {
                id: id.to_owned(),
                repository: Some(repository.to_owned()),
            })
        }
        _ => Err("write a repository's app as `repository:NAME:ID`".into()),
    }
}

fn parse_pool(words: &[String], before: &[PoolLine], line: usize) -> Parsed<PoolLine> {
    let form =
        "write `pool server \"ALIAS\"`, `pool run OWNER JOB [on \"ALIAS\"] [for DURATION]`, \
                `pool wait OWNER JOB [after JOB]`, \
                `pool done JOB passed|failed [took DURATION] [on \"ALIAS\"]`, \
                `pool priority \"CHAT\"` or `pool side-queue \"CHAT\"`";
    let Some((what, rest)) = words.split_first() else {
        return Err(form.into());
    };
    let mut pooled = PoolLine {
        what: what.clone(),
        owner: None,
        job: None,
        server: None,
        after: None,
        passed: None,
        millis: None,
        line,
    };
    // The options after a line's fixed words, each at most once.
    let options = |words: &[String], allowed: &[&str]| -> Parsed<Vec<(String, String)>> {
        let mut found: Vec<(String, String)> = Vec::new();
        let mut words = words.iter();
        while let Some(option) = words.next() {
            if !allowed.contains(&option.as_str()) {
                return Err(form.into());
            }
            if found.iter().any(|(named, _)| named == option) {
                return Err(format!("`{option}` is said once"));
            }
            let value = words.next().ok_or_else(|| String::from(form))?;
            found.push((option.clone(), value.clone()));
        }
        Ok(found)
    };
    let millis = |word: &str| -> Parsed<u64> {
        let length = duration(word)?;
        if length.is_zero() {
            return Err(format!("{word} is no time a job runs for"));
        }
        Ok(u64::try_from(length.as_millis()).unwrap_or(u64::MAX))
    };
    match (what.as_str(), rest) {
        ("server", [alias]) => {
            if !pool_alias(alias) {
                return Err(format!(
                    "{alias:?} is no server alias: letters, digits and `_ . @ -`, \
                     starting with a letter or digit"
                ));
            }
            if before
                .iter()
                .any(|done| done.what == "server" && done.server.as_ref() == Some(alias))
            {
                return Err(format!("the server {alias:?} is added once"));
            }
            pooled.server = Some(alias.clone());
        }
        ("priority" | "side-queue", [chat]) => {
            if chat == POOL_MANAGER {
                return Err(format!(
                    "`pool {what}` marks a chat; the merge manager's work has its own standing"
                ));
            }
            if before
                .iter()
                .any(|done| done.what == *what && done.owner.as_ref() == Some(chat))
            {
                return Err(format!("{chat:?} is marked so once"));
            }
            pooled.owner = Some(chat.clone());
        }
        ("run" | "wait", [owner, job, rest @ ..]) => {
            let allowed: &[&str] = if what == "run" {
                &["on", "for"]
            } else {
                &["after"]
            };
            for (option, value) in options(rest, allowed)? {
                match option.as_str() {
                    "on" => pooled.server = Some(value),
                    "for" => pooled.millis = Some(millis(&value)?),
                    _ => {
                        if value == *job {
                            return Err(format!("{job} cannot wait for itself"));
                        }
                        pooled.after = Some(value);
                    }
                }
            }
            if before.iter().any(|done| {
                matches!(done.what.as_str(), "run" | "wait")
                    && done.owner.as_ref() == Some(owner)
                    && done.job.as_ref() == Some(job)
            }) {
                return Err(format!("{owner:?} already has {job} in the pool"));
            }
            pooled.owner = Some(owner.clone());
            pooled.job = Some(job.clone());
        }
        ("done", [job, outcome, rest @ ..]) => {
            pooled.passed = Some(match outcome.as_str() {
                "passed" => true,
                "failed" => false,
                _ => {
                    return Err(format!(
                        "a finished run `passed` or `failed`, not `{outcome}`"
                    ))
                }
            });
            for (option, value) in options(rest, &["took", "on"])? {
                match option.as_str() {
                    "took" => pooled.millis = Some(millis(&value)?),
                    _ => pooled.server = Some(value),
                }
            }
            pooled.job = Some(job.clone());
        }
        _ => return Err(form.into()),
    }
    Ok(pooled)
}

/// Checks whether `alias` matches the pool scheduler's server alias rules: 1-64 ASCII
/// [A-Za-z0-9_.@-], starting alphanumeric, not "local", and no "..".
fn pool_alias(alias: &str) -> bool {
    let bytes = alias.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && alias != "local"
        && !alias.contains("..")
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'@' | b'-'))
}

/// What the `pool` lines name must be there once every line is read: each
/// owner a `chat` or the merge manager, each server one a `pool server` line
/// adds, and each job a waiting job waits for one its owner has in the pool.
fn check_pool(script: &Script, mutator: bool) -> Result<(), ScriptError> {
    for pooled in &script.pool {
        let fail = |message: String| ScriptError {
            line: pooled.line,
            message,
        };
        if !mutator {
            return Err(fail(
                "the Test Worker Pool is the Mutator's Test Jobs page: declare `app mutator`"
                    .into(),
            ));
        }
        if let Some(owner) = &pooled.owner {
            let listed = script.chats.iter().any(|chat| chat.title == *owner);
            if !listed && owner != POOL_MANAGER {
                return Err(fail(format!(
                    "no `chat` sets up {owner:?}: the pool's work is a listed chat's \
                     or the merge manager's (`{POOL_MANAGER}`)"
                )));
            }
        }
        if pooled.what != "server" {
            if let Some(server) = &pooled.server {
                if !script
                    .pool
                    .iter()
                    .any(|done| done.what == "server" && done.server.as_ref() == Some(server))
                {
                    return Err(fail(format!(
                        "no `pool server {server:?}` adds the server it names"
                    )));
                }
            }
        }
        if let Some(after) = &pooled.after {
            if !script.pool.iter().any(|done| {
                matches!(done.what.as_str(), "run" | "wait")
                    && done.owner == pooled.owner
                    && done.job.as_ref() == Some(after)
            }) {
                return Err(fail(format!(
                    "{after} is none of {:?}'s jobs in the pool: a job waits for one of its own",
                    pooled.owner.as_deref().unwrap_or_default()
                )));
            }
        }
    }
    Ok(())
}

/// Parses a `manager` line and enforces that the action is valid given prior `before` lines in the
/// order a real merge manager can perform them.
fn parse_manager(words: &[String], before: &[ManagerLine], line: usize) -> Parsed<ManagerLine> {
    let form = "write `manager landed|integrated|conflict|queued \"CHAT\"`, `manager gate` or \
                `manager approve-dependency \"CHAT\" CRATE VERSION [young|unestablished] sha SHA \
                reason \"TEXT\" [eligible DATE] [criteria NAME]`";
    let did = |what: &str| before.iter().any(|done| done.did == what);
    if did(HELD) && words.first().map(String::as_str) != Some(HELD) {
        return Err(format!(
            "a manager holding a landing for dependency approval takes nothing else in: \
             every other `manager` line comes before `manager {HELD}`"
        ));
    }
    let (did_now, chat) = match words {
        [held, chat, release @ ..] if held == HELD => {
            if did("gate") || did("integrated") || did("queued") {
                return Err(format!(
                    "the manager holds a landing only once its gate passed: \
                     `manager {HELD}` takes the place of `manager integrated`, `gate` and `queued`"
                ));
            }
            if before
                .iter()
                .any(|done| done.chat.as_ref() == Some(chat) && done.did != HELD)
            {
                return Err(format!(
                    "the manager's history already holds {chat:?}'s work"
                ));
            }
            let release = parse_held_release(release, form)?;
            if before.iter().any(|done| {
                done.release.as_ref().is_some_and(|held| {
                    held.name.eq_ignore_ascii_case(&release.name) && held.version == release.version
                })
            }) {
                return Err(format!(
                    "the manager already asks about {} {}",
                    release.name, release.version
                ));
            }
            return Ok(ManagerLine {
                did: HELD.to_owned(),
                chat: Some(chat.clone()),
                release: Some(release),
                line,
            });
        }
        [gate] if gate == "gate" => {
            if did("gate") {
                return Err("the manager runs one gate at a time".into());
            }
            if !did("integrated") {
                return Err("a gate builds and tests the work the manager integrated: \
                     a `manager integrated \"CHAT\"` line comes before it"
                    .into());
            }
            ("gate", None)
        }
        [work, chat] if MANAGER_WORK.contains(&work.as_str()) => {
            if before.iter().any(|done| done.chat.as_ref() == Some(chat)) {
                return Err(format!(
                    "the manager's history already holds {chat:?}'s work"
                ));
            }
            match work.as_str() {
                "queued" if !did("gate") => {
                    return Err(
                        "a manager with no gate running takes queued work in at once: \
                         `manager queued` follows `manager gate`"
                            .into(),
                    )
                }
                "landed" if did("integrated") => {
                    return Err(
                        "work the manager integrated lands together with what it lands next: \
                         `manager landed` comes before every `manager integrated`"
                            .into(),
                    )
                }
                "landed" | "integrated" | "conflict" if did("gate") => {
                    return Err(format!(
                        "while its gate runs the manager takes nothing in: \
                         `manager {work}` comes before `manager gate`"
                    ))
                }
                _ => {}
            }
            (work.as_str(), Some(chat.clone()))
        }
        _ => return Err(form.into()),
    };
    Ok(ManagerLine {
        did: did_now.to_owned(),
        chat,
        release: None,
        line,
    })
}

const HELD: &str = "approve-dependency";

fn parse_held_release(words: &[String], form: &str) -> Parsed<HeldRelease> {
    let [name, version, options @ ..] = words else {
        return Err(form.into());
    };
    let (kind, options) = match options.split_first() {
        Some((kind, rest)) if kind == "young" => ("young_release", rest),
        Some((kind, rest)) if kind == "unestablished" => ("unestablished_crate", rest),
        _ => ("young_release", options),
    };
    let mut release = HeldRelease {
        kind: kind.to_owned(),
        name: name.clone(),
        version: version.clone(),
        sha256: String::new(),
        reason: String::new(),
        eligible_date: None,
        criteria: None,
    };
    let mut seen = Vec::new();
    options_of(options, |option, value| {
        if seen.contains(&option.to_owned()) {
            return Err(format!("`{option}` comes once"));
        }
        seen.push(option.to_owned());
        match option {
            "sha" => {
                if value.len() != 64
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                {
                    return Err(format!(
                        "{value} is no SHA-256 digest: 64 lowercase hexadecimal digits, \
                         as `Cargo.lock` records a crate's checksum"
                    ));
                }
                release.sha256 = value.to_owned();
            }
            "reason" => release.reason = value.to_owned(),
            "eligible" => {
                let parts: Vec<&str> = value.split('-').collect();
                let digits = |part: &str, count: usize| {
                    part.len() == count && part.bytes().all(|byte| byte.is_ascii_digit())
                };
                if !(parts.len() == 3
                    && digits(parts[0], 4)
                    && digits(parts[1], 2)
                    && digits(parts[2], 2))
                {
                    return Err(format!("{value} is no day: write YYYY-MM-DD"));
                }
                release.eligible_date = Some(value.to_owned());
            }
            "criteria" => {
                if !["safe-to-run", "safe-to-deploy"].contains(&value) {
                    return Err(format!(
                        "{value} is no criterion an audit declares: safe-to-run or safe-to-deploy"
                    ));
                }
                release.criteria = Some(value.to_owned());
            }
            _ => return Err(form.into()),
        }
        Ok(())
    })?;
    if release.sha256.is_empty() {
        return Err("a release is named with its archive's digest: add `sha SHA`".into());
    }
    if release.reason.trim().is_empty() {
        return Err(
            "the card says why the release is allowed: add `reason \"TEXT\"`, \
             as its exception list or audit says it"
                .into(),
        );
    }
    match release.kind.as_str() {
        "young_release" if release.criteria.is_some() => {
            Err("only an unestablished crate is declared under a criterion".into())
        }
        "unestablished_crate" if release.eligible_date.is_some() => {
            Err("only a young release becomes old enough on a day".into())
        }
        "unestablished_crate" if release.criteria.is_none() => Err(
            "an unestablished crate is approved under the criterion its audit declares: \
             add `criteria safe-to-run` or `criteria safe-to-deploy`"
                .into(),
        ),
        _ => Ok(release),
    }
}

/// A running gate's `jobs PASSED/TOTAL` and `running N`, in either order;
/// `running` needs `jobs`, and the jobs running are among those not passed.
fn parse_gate_jobs(options: &[String]) -> Parsed<Option<GateJobs>> {
    let mut jobs = None;
    let mut running = None;
    options_of(options, |name, value| match name {
        "jobs" => {
            let counts = value
                .split_once('/')
                .and_then(|(passed, total)| Some((passed.parse().ok()?, total.parse().ok()?)))
                .filter(|(passed, total): &(u32, u32)| passed <= total && (1..=999).contains(total))
                .ok_or_else(|| {
                    format!("`jobs {value}` is no PASSED/TOTAL, with TOTAL from 1 to 999 and PASSED at most TOTAL")
                })?;
            jobs = Some(counts);
            Ok(())
        }
        "running" => {
            running = Some(
                value
                    .parse::<u32>()
                    .map_err(|_| format!("`running {value}` is no count of jobs"))?,
            );
            Ok(())
        }
        _ => Err(format!(
            "a running gate takes `jobs` and `running`, not `{name}`"
        )),
    })?;
    let Some((passed, total)) = jobs else {
        return match running {
            Some(_) => {
                Err("`running N` counts jobs of a gate whose `jobs PASSED/TOTAL` it names".into())
            }
            None => Ok(None),
        };
    };
    let running = running.unwrap_or(0);
    if running > total - passed {
        return Err(format!(
            "{running} jobs cannot run when {} of {total} are left",
            total - passed
        ));
    }
    Ok(Some(GateJobs {
        passed,
        total,
        running,
    }))
}

pub(super) fn titled(script: &Script, title: &str) -> bool {
    script.chats.iter().any(|chat| chat.title == title)
        || script.new_chats.iter().any(|chat| chat.title == title)
        || script
            .reviews
            .iter()
            .any(|review| review.code == title || review.lens.as_deref() == Some(title))
}

fn parse_appearance(verb: &str, words: &[String]) -> Parsed<(String, serde_json::Value)> {
    Ok(match verb {
        "theme" => (
            "theme".into(),
            serde_json::Value::String(one(words, "theme NAME")?.clone()),
        ),
        "text-size" => {
            let percent = one(words, "text-size PERCENT")
                .and_then(|word| number::<u64>(word.trim_end_matches('%')))?;
            ("text_size".into(), serde_json::json!(percent))
        }
        "high-contrast" | "reduced-motion" => {
            let on = switch(one(words, &format!("{verb} on|off"))?)?;
            (verb.replace('-', "_"), serde_json::Value::Bool(on))
        }
        _ => {
            let [field, value] = words else {
                return Err("write `appearance FIELD JSON`".into());
            };
            let value = serde_json::from_str(value)
                .map_err(|error| format!("{value} is no JSON value: {error}"))?;
            (field.clone(), value)
        }
    })
}

fn parse_display(words: &[String]) -> Parsed<Display> {
    let (mode, rest) = words
        .split_first()
        .ok_or("write `display WIDTHxHEIGHT@HZ [scale PERCENT]`")?;
    let (size, refresh) = mode.split_once('@').unwrap_or((mode, "60"));
    let (width, height) = size
        .split_once('x')
        .ok_or_else(|| format!("{size} is no WIDTHxHEIGHT"))?;
    let mut display = Display {
        width: number(width)?,
        height: number(height)?,
        refresh_hz: number(refresh)?,
        scale_percent: 100,
    };
    match rest {
        [] => {}
        [scale, percent] if scale == "scale" => {
            display.scale_percent = number(percent.trim_end_matches('%'))?;
        }
        _ => return Err("write `display WIDTHxHEIGHT@HZ [scale PERCENT]`".into()),
    }
    if display.width < 320 || display.height < 240 {
        return Err("a display is at least 320x240".into());
    }
    if !(24..=360).contains(&display.refresh_hz) {
        return Err("a display refreshes between 24 and 360 times a second".into());
    }
    if !(100..=300).contains(&display.scale_percent) || !display.scale_percent.is_multiple_of(25) {
        return Err("scale is 100% to 300% in steps of 25%".into());
    }
    Ok(display)
}

fn parse_action(verb: &str, words: &[String], keyboard: &Keyboard) -> Parsed<Action> {
    Ok(match verb {
        "wait" => match words {
            [time] => Action::Wait(duration(time)?),
            [for_, rest @ ..] if for_ == "for" => {
                let (target, options) = parse_target(rest)?;
                let mut within = Duration::from_secs(10);
                options_of(options, |name, value| match name {
                    "within" => {
                        within = duration(value)?;
                        Ok(())
                    }
                    _ => Err(format!("`wait for` takes `within`, not `{name}`")),
                })?;
                Action::WaitFor { target, within }
            }
            _ => return Err("write `wait DURATION` or `wait for TARGET [within DURATION]`".into()),
        },
        "mark" => {
            let name = one(words, "mark NAME")?;
            if !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err("a mark's name is letters, digits, `-` and `_`".into());
            }
            if name == "failed" {
                return Err(
                    "`failed` names the picture of a failed line; mark another name".into(),
                );
            }
            Action::Mark(name.clone())
        }
        "key" => match words {
            [key] => Action::Key(chord(key, keyboard)?),
            [key, word, held] if word == "for" => {
                let held = duration(held)?;
                if held.is_zero() {
                    return Err("a key is held for some time: write `key KEY for 1.5s`".into());
                }
                Action::HoldKey {
                    chord: chord(key, keyboard)?,
                    held,
                }
            }
            _ => return Err("write `key KEY [for DURATION]`".into()),
        },
        "type" => {
            let (text, options) = words.split_first().ok_or("write `type \"TEXT\"`")?;
            let mut cadence = Duration::from_millis(110);
            options_of(options, |name, value| match name {
                "cadence" => {
                    cadence = duration(value)?;
                    Ok(())
                }
                _ => Err(format!("`type` takes `cadence`, not `{name}`")),
            })?;
            for character in text.chars() {
                if keyboard.typed(character).is_none() {
                    return Err(format!(
                        "the {} keyboard cannot type {character:?}",
                        keyboard.layout
                    ));
                }
            }
            Action::Type {
                text: text.clone(),
                cadence,
            }
        }
        "open" => Action::Open {
            label: one(words, "open \"Start menu entry\"")?.clone(),
        },
        "glide" | "drag" => {
            let (target, options) = parse_target(words)?;
            let mut over = None;
            let mut ease = Ease::IN_OUT;
            options_of(options, |name, value| match name {
                "over" => {
                    over = Some(duration(value)?);
                    Ok(())
                }
                "ease" => {
                    ease = parse_ease(value)?;
                    Ok(())
                }
                _ => Err(format!("`{verb}` takes `over` and `ease`, not `{name}`")),
            })?;
            if verb == "glide" {
                Action::Glide { target, over, ease }
            } else {
                Action::Drag { target, over, ease }
            }
        }
        "scroll" | "agent-scroll" => {
            let usage = || format!("write `{verb} up|down N [over DURATION]`");
            let (direction, count, rest) = match words {
                [direction, count, rest @ ..] => (direction, count, rest),
                _ => return Err(usage()),
            };
            let sign = match direction.as_str() {
                "down" => 1,
                "up" => -1,
                _ => return Err(usage()),
            };
            let count: i32 = count
                .parse()
                .ok()
                .filter(|count| (1..=200).contains(count))
                .ok_or_else(|| format!("{count} is no number of notches from 1 to 200"))?;
            let over = match rest {
                [] => Duration::from_millis(60) * count.unsigned_abs(),
                [word, value] if word == "over" => duration(value)?,
                _ => return Err(usage()),
            };
            if verb == "scroll" {
                Action::Scroll {
                    notches: sign * count,
                    over,
                }
            } else {
                Action::AgentScroll {
                    notches: sign * count,
                    over,
                }
            }
        }
        "move" => {
            let (target, options) = parse_target(words)?;
            options_of(options, |name, _| Err(format!("`move` takes no `{name}`")))?;
            Action::Jump(target)
        }
        "click" | "double-click" | "right-click" | "middle-click" => {
            let target = if words.is_empty() {
                None
            } else {
                let (target, options) = parse_target(words)?;
                options_of(options, |name, _| {
                    Err(format!("`{verb}` takes no `{name}`"))
                })?;
                Some(target)
            };
            let (button, count) = match verb {
                "click" => (Button::Primary, 1),
                "double-click" => (Button::Primary, 2),
                "right-click" => (Button::Secondary, 1),
                _ => (Button::Middle, 1),
            };
            Action::Click {
                target,
                button,
                count,
            }
        }
        "press" | "release" => {
            let button = match words {
                [] => Button::Primary,
                [name] => match name.as_str() {
                    "primary" | "left" => Button::Primary,
                    "secondary" | "right" => Button::Secondary,
                    "middle" => Button::Middle,
                    _ => return Err(format!("{name} is no pointer button")),
                },
                _ => return Err(format!("write `{verb} [primary|secondary|middle]`")),
            };
            if verb == "press" {
                Action::Press(button)
            } else {
                Action::Release(button)
            }
        }
        "ask" => {
            let [chat, text] = words else {
                return Err("write `ask \"CHAT\" \"TEXT\"`".into());
            };
            if text.len() > MAX_CUE_TEXT {
                return Err(format!("an `ask` holds at most {MAX_CUE_TEXT} bytes"));
            }
            Action::Ask {
                chat: chat.clone(),
                text: text.clone(),
            }
        }
        "reply" => {
            let [chat, text, options @ ..] = words else {
                return Err(
                    "write `reply \"CHAT\" \"TEXT\" [cadence DURATION]` or `reply \"CHAT\" <<END`"
                        .into(),
                );
            };
            let mut cadence = Duration::from_millis(60);
            let mut model = None;
            options_of(options, |name, value| match name {
                "cadence" => {
                    cadence = duration(value)?;
                    Ok(())
                }
                "model" => {
                    model = Some(value.to_owned());
                    Ok(())
                }
                _ => Err(format!("`reply` takes `cadence` and `model`, not `{name}`")),
            })?;
            if text
                .split_inclusive(char::is_whitespace)
                .any(|word| word.len() > MAX_CUE_TEXT)
            {
                return Err(format!(
                    "a `reply` streams words of at most {MAX_CUE_TEXT} bytes"
                ));
            }
            Action::Reply {
                chat: chat.clone(),
                text: text.clone(),
                cadence,
                model,
            }
        }
        "progress" => {
            let (chat, text, update) = match words {
                [chat, text] => (chat, text, false),
                [chat, text, word] if word == "update" => (chat, text, true),
                _ => return Err("write `progress \"CHAT\" \"TEXT\" [update]`".into()),
            };
            if text.len() > MAX_CUE_TEXT {
                return Err(format!(
                    "a `progress` line holds at most {MAX_CUE_TEXT} bytes"
                ));
            }
            Action::Progress {
                chat: chat.clone(),
                text: text.clone(),
                update,
            }
        }
        "offer" => {
            let (chat, offer, path) = match words {
                [chat, offer] => (chat, offer, None),
                [chat, offer, path] if offer == "untested" => (chat, offer, Some(path)),
                _ => {
                    return Err(
                        "write `offer \"CHAT\" try|approve|untested|none`, or `offer \"CHAT\" untested \"PATH\"`"
                            .into(),
                    )
                }
            };
            let offer = match offer.as_str() {
                "try" => Offer::Try,
                "approve" => Offer::Approve,
                "untested" => {
                    if path.is_some_and(|path| path.is_empty() || path.len() > MAX_CUE_TEXT) {
                        return Err(format!(
                            "an `offer … untested` names a file of at most {MAX_CUE_TEXT} bytes"
                        ));
                    }
                    Offer::Untested(path.cloned())
                }
                "none" => Offer::Nothing,
                other => {
                    return Err(format!(
                        "a chat offers `try`, `approve`, `untested` or `none`, not `{other}`"
                    ))
                }
            };
            Action::Offer {
                chat: chat.clone(),
                offer,
            }
        }
        "gate" => {
            let usage = "write `gate \"CHAT\" running [jobs PASSED/TOTAL] [running N]`, \
                         `gate \"CHAT\" passed` or `gate \"CHAT\" failed`";
            let [chat, state, options @ ..] = words else {
                return Err(usage.into());
            };
            let gate = match (state.as_str(), options) {
                ("passed", []) => Gate::Passed,
                ("failed", []) => Gate::Failed,
                ("running", options) => Gate::Running(parse_gate_jobs(options)?),
                ("passed" | "failed", _) => return Err(usage.into()),
                (other, _) => {
                    return Err(format!(
                        "a gate is `running`, `passed` or `failed`, not `{other}`"
                    ))
                }
            };
            Action::Gate {
                chat: chat.clone(),
                gate,
            }
        }
        "queued" => {
            let [chat] = words else {
                return Err("write `queued \"CHAT\"`".into());
            };
            Action::Queued { chat: chat.clone() }
        }
        "landed" => {
            let (chat, restart) = match words {
                [chat] => (chat, false),
                [chat, word] if word == "restart" => (chat, true),
                _ => return Err("write `landed \"CHAT\" [restart]`".into()),
            };
            Action::Landed {
                chat: chat.clone(),
                restart,
            }
        }
        "finish-review" => {
            let [chat] = words else {
                return Err("write `finish-review \"CHAT\"`".into());
            };
            Action::FinishReview { chat: chat.clone() }
        }
        "take-over" => {
            let [chat, rest @ ..] = words else {
                return Err("write `take-over \"CHAT\" window \"TITLE\" [tint N]`".into());
            };
            let (window, options) = parse_target(rest)?;
            let mut tint = 0;
            options_of(options, |name, value| match name {
                "tint" => {
                    tint = value
                        .parse()
                        .ok()
                        .filter(|tint| *tint < 8)
                        .ok_or_else(|| format!("{value} is no tint from 0 to 7"))?;
                    Ok(())
                }
                _ => Err(format!("`take-over` takes `tint`, not `{name}`")),
            })?;
            Action::TakeOver {
                chat: chat.clone(),
                window,
                tint,
            }
        }
        "agent-glide" => {
            let (target, options) = parse_target(words)?;
            let mut over = None;
            options_of(options, |name, value| match name {
                "over" => {
                    over = Some(duration(value)?);
                    Ok(())
                }
                _ => Err(format!("`agent-glide` takes `over`, not `{name}`")),
            })?;
            Action::AgentGlide { target, over }
        }
        "agent-click" | "take-back" => {
            let target = if words.is_empty() {
                None
            } else {
                let (target, options) = parse_target(words)?;
                options_of(options, |name, _| {
                    Err(format!("`{verb}` takes no `{name}`"))
                })?;
                Some(target)
            };
            if verb == "agent-click" {
                Action::AgentClick { target }
            } else {
                Action::TakeBack { target }
            }
        }
        "agent-key" => Action::AgentKey(chord(one(words, "agent-key KEY")?, keyboard)?),
        "agent-type" => {
            let (text, options) = words.split_first().ok_or("write `agent-type \"TEXT\"`")?;
            let mut cadence = Duration::from_millis(70);
            options_of(options, |name, value| match name {
                "cadence" => {
                    cadence = duration(value)?;
                    Ok(())
                }
                _ => Err(format!("`agent-type` takes `cadence`, not `{name}`")),
            })?;
            Action::AgentType {
                text: text.clone(),
                cadence,
            }
        }
        "resume" => Action::Resume {
            chat: one(words, "resume \"CHAT\"")?.clone(),
        },
        "hold" => {
            let [for_, window, title, options @ ..] = words else {
                return Err(HOLD_FORM.into());
            };
            if for_ != "for" || window != "window" {
                return Err(HOLD_FORM.into());
            }
            if title.is_empty() {
                return Err("`hold for window` names a part of the title to wait for".into());
            }
            let mut within = Duration::from_secs(30);
            options_of(options, |name, value| match name {
                "within" => {
                    within = duration(value)?;
                    Ok(())
                }
                _ => Err(format!("`hold for` takes `within`, not `{name}`")),
            })?;
            Action::HoldFor {
                title: title.clone(),
                within,
            }
        }
        _ => return Err(format!("`{verb}` is no script command")),
    })
}

fn parse_target(words: &[String]) -> Parsed<(Target, &[String])> {
    let (first, rest) = words.split_first().ok_or("name where the pointer goes")?;
    let (mut target, mut rest) = match first.as_str() {
        "control" => {
            let [role, label, rest @ ..] = rest else {
                return Err("write `control ROLE \"LABEL\" [in APP-OR-TITLE]`".into());
            };
            let (within, rest) = match rest {
                [word, place, rest @ ..] if word == "in" => (Some(place.clone()), rest),
                _ => (None, rest),
            };
            (
                Target::Control {
                    role: role.clone(),
                    label: label.clone(),
                    within,
                    offset: (0.0, 0.0),
                },
                rest,
            )
        }
        "window" => {
            let (containing, rest) = match rest {
                [word, rest @ ..] if word == "containing" => (true, rest),
                _ => (false, rest),
            };
            let [title, rest @ ..] = rest else {
                return Err("write `window \"TITLE\"` or `window containing \"TEXT\"`".into());
            };
            (
                Target::Window {
                    title: title.clone(),
                    offset: (0.0, 0.0),
                    containing,
                },
                rest,
            )
        }
        point => {
            let (x, y) = pair(point)?;
            (Target::Point { x, y }, rest)
        }
    };
    if let [word, value, remaining @ ..] = rest {
        if word == "offset" {
            let shift = pair(value)?;
            match &mut target {
                Target::Control { offset, .. } | Target::Window { offset, .. } => *offset = shift,
                Target::Point { .. } => return Err("a point needs no offset".into()),
            }
            rest = remaining;
        }
    }
    Ok((target, rest))
}

fn options_of(words: &[String], mut take: impl FnMut(&str, &str) -> Parsed<()>) -> Parsed<()> {
    let mut words = words.iter();
    while let Some(name) = words.next() {
        let value = words
            .next()
            .ok_or_else(|| format!("`{name}` needs a value"))?;
        take(name, value)?;
    }
    Ok(())
}

fn parse_ease(word: &str) -> Parsed<Ease> {
    Ok(match word {
        "linear" => Ease::LINEAR,
        "in-out" | "ease" => Ease::IN_OUT,
        "in" => Ease::IN,
        "out" => Ease::OUT,
        _ => {
            let inner = word
                .strip_prefix("bezier(")
                .and_then(|rest| rest.strip_suffix(')'))
                .ok_or_else(|| {
                    format!("{word} is no ease: linear, in-out, in, out or bezier(x1,y1,x2,y2)")
                })?;
            let values = inner
                .split(',')
                .map(|value| value.trim().parse::<f64>().map_err(|e| e.to_string()))
                .collect::<Parsed<Vec<_>>>()?;
            let [x1, y1, x2, y2] = values[..] else {
                return Err("bezier takes four numbers".into());
            };
            if !(0.0..=1.0).contains(&x1) || !(0.0..=1.0).contains(&x2) {
                return Err("a bezier's x values lie between 0 and 1".into());
            }
            Ease::bezier(x1, y1, x2, y2)
        }
    })
}

fn chord(spelled: &str, keyboard: &Keyboard) -> Parsed<KeyChord> {
    let parts = spelled.split('+').collect::<Vec<_>>();
    let (key, modifiers) = parts.split_last().ok_or("name a key")?;
    let mut modifiers = modifiers
        .iter()
        .map(|name| {
            Ok(match name.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => keyboard::LEFT_CTRL,
                "shift" => keyboard::LEFT_SHIFT,
                "alt" => keyboard::ALT,
                "altgr" => keyboard::ALT_GR,
                "super" | "meta" => keyboard::LEFT_META,
                other => return Err(format!("{other} is no modifier")),
            })
        })
        .collect::<Parsed<Vec<_>>>()?;
    let (key, needed) = keyboard
        .named(&key.to_lowercase())
        .ok_or_else(|| format!("{key} is no key of the {} keyboard", keyboard.layout))?;
    for modifier in needed {
        if !modifiers.contains(&modifier) {
            modifiers.push(modifier);
        }
    }
    Ok(KeyChord {
        modifiers,
        key,
        spelled: spelled.into(),
    })
}

/// Parses a `saved-build` line; option tokens after `SUBJECT` may appear in any order, each at most
/// once.
fn parse_saved_build(words: &[String], earlier: &[SavedBuild], line: usize) -> Parsed<SavedBuild> {
    const FORM: &str = "write `saved-build \"SUBJECT\" started YYYY-MM-DDTHH:MM:SSZ \
                        [last-booted YYYY-MM-DDTHH:MM:SSZ] [commit HEX] [current|loaded] \
                        [tested|untested|local-changes]`";
    let Some((subject, mut rest)) = words.split_first() else {
        return Err(FORM.into());
    };
    if subject.trim().is_empty()
        || subject.chars().any(char::is_control)
        || subject.len() > MAX_SAVED_BUILD_SUBJECT
    {
        return Err(format!(
            "{subject:?} is no commit subject: up to {MAX_SAVED_BUILD_SUBJECT} bytes of text on one line"
        ));
    }
    if earlier.len() == SAVED_BUILDS_KEPT {
        return Err(format!(
            "SeedDesk keeps {SAVED_BUILDS_KEPT} saved builds, and the lines before name them all"
        ));
    }
    let time = |name: &str, word: &str| {
        parse_clock(word)
            .map(utc_text)
            .map_err(|message| message.replace("`clock ", &format!("`{name} ")))
    };
    let (mut started, mut last_booted, mut commit, mut standing, mut acceptance) =
        (None, None, None, None, None);
    let once = |taken: bool, word: &str| {
        if taken {
            Err(format!("a saved build names its `{word}` once"))
        } else {
            Ok(())
        }
    };
    while let Some((word, after)) = rest.split_first() {
        rest = after;
        match word.as_str() {
            "started" | "last-booted" | "commit" => {
                let Some((value, after)) = rest.split_first() else {
                    return Err(format!("`{word}` takes a value: {FORM}"));
                };
                rest = after;
                match word.as_str() {
                    "started" => {
                        once(started.is_some(), word)?;
                        started = Some(time(word, value)?);
                    }
                    "last-booted" => {
                        once(last_booted.is_some(), word)?;
                        last_booted = Some(time(word, value)?);
                    }
                    _ => {
                        once(commit.is_some(), word)?;
                        if !(7..=40).contains(&value.len())
                            || !value
                                .bytes()
                                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                        {
                            return Err(format!(
                                "{value} is no commit: 7 to 40 lowercase hexadecimal digits"
                            ));
                        }
                        commit = Some(value.clone());
                    }
                }
            }
            "current" | "loaded" => {
                once(standing.is_some(), "current|loaded")?;
                standing = Some(if word == "current" {
                    Standing::Current
                } else {
                    Standing::Loaded
                });
            }
            "tested" | "untested" | "local-changes" => {
                once(acceptance.is_some(), "tested|untested|local-changes")?;
                acceptance = Some(match word.as_str() {
                    "tested" => "gated",
                    "untested" => "ungated",
                    _ => "dirty",
                });
            }
            other => return Err(format!("`{other}` says nothing of a saved build: {FORM}")),
        }
    }
    let started = started.ok_or_else(|| format!("a saved build says when it `started`: {FORM}"))?;
    let last_booted = last_booted.unwrap_or_else(|| started.clone());
    // The times are written alike, so their text orders them.
    if last_booted < started {
        return Err(format!(
            "a build last booted at {last_booted} before it first started at {started}"
        ));
    }
    if standing.is_some() {
        if let Some(other) = earlier.iter().find(|other| other.standing.is_some()) {
            return Err(format!(
                "SeedDesk runs one build at a time, and line {} names it already",
                other.line
            ));
        }
    }
    // A commit the line leaves out is made up from the line, the same in
    // every recording.
    let commit = commit.unwrap_or_else(|| {
        use sha2::{Digest, Sha256};
        Sha256::digest(format!("footage saved build {subject} {started}").as_bytes())
            .iter()
            .take(20)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    });
    Ok(SavedBuild {
        subject: subject.clone(),
        started,
        last_booted,
        commit,
        standing,
        acceptance: acceptance.unwrap_or("gated"),
        line,
    })
}

fn parse_wifi(words: &[String]) -> Parsed<Wireless> {
    let form = "write `wifi \"NAME\" [signal PERCENT]`";
    let (name, signal) = match words {
        [name] => (name, 80),
        [name, word, signal] if word == "signal" => (name, number::<u8>(signal)?),
        _ => return Err(form.into()),
    };
    if name.trim().is_empty() || name.chars().any(char::is_control) || name.len() > 96 {
        return Err(format!(
            "{name:?} is no network name: up to 96 bytes of text a person reads"
        ));
    }
    if signal > 100 {
        return Err(format!("a signal is 0 to 100 percent, not {signal}"));
    }
    Ok(Wireless {
        name: name.clone(),
        signal,
    })
}

/// The years a `clock` line may name. The harness keeps wall time in
/// nanoseconds since the Unix epoch in a 64-bit word, which lasts into 2554;
/// a recording starting by 2399 is far within that.
const CLOCK_YEARS: std::ops::RangeInclusive<i64> = 1970..=2399;

/// `clock YYYY-MM-DDTHH:MM[:SS]Z`: where the session's wall time starts, as
/// time since the Unix epoch. It is written in UTC, the zone the bar and every
/// app of a recording show the time in, so the hour written is the hour shown.
fn parse_clock(word: &str) -> Parsed<Duration> {
    const EXAMPLE: &str = "`clock 2026-12-23T18:59:00Z`";
    let Some(stamp) = word.strip_suffix('Z') else {
        return Err(format!(
            "{word} is no time in UTC: write it as {EXAMPLE}, ending in Z; the bar shows the \
             session's time in UTC, so the hour written is the hour it shows"
        ));
    };
    let malformed = || {
        format!("{word} is no date and time: write it as {EXAMPLE} (year-month-day, T, hour:minute:second, Z)")
    };
    let (date, time) = stamp.split_once('T').ok_or_else(malformed)?;
    let digits = |part: &str, width: usize| -> Parsed<u32> {
        if part.len() == width && part.bytes().all(|byte| byte.is_ascii_digit()) {
            part.parse().map_err(|_| malformed())
        } else {
            Err(malformed())
        }
    };
    let date = date.split('-').collect::<Vec<_>>();
    let [year, month, day] = date.as_slice() else {
        return Err(malformed());
    };
    let (year, month, day) = (
        i64::from(digits(year, 4)?),
        digits(month, 2)?,
        digits(day, 2)?,
    );
    let time = time.split(':').collect::<Vec<_>>();
    let (hour, minute, second) = match time.as_slice() {
        [hour, minute] => (digits(hour, 2)?, digits(minute, 2)?, 0),
        [hour, minute, second] => (digits(hour, 2)?, digits(minute, 2)?, digits(second, 2)?),
        _ => return Err(malformed()),
    };
    if !CLOCK_YEARS.contains(&year) {
        return Err(format!(
            "{word} lies in {year}; a recording's clock starts in a year from {} to {}",
            CLOCK_YEARS.start(),
            CLOCK_YEARS.end()
        ));
    }
    if !(1..=12).contains(&month) {
        return Err(format!("{word} names month {month}; months run 01 to 12"));
    }
    let days = days_in_month(year, month);
    if !(1..=days).contains(&day) {
        return Err(format!(
            "{word} names day {day} of a month with {days} days"
        ));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(format!(
            "{word} is no time of day: hours run 00 to 23, minutes and seconds 00 to 59"
        ));
    }
    let seconds =
        days_from_civil(year, month, day) * 86_400 + i64::from(hour * 3600 + minute * 60 + second);
    Ok(Duration::from_secs(
        u64::try_from(seconds).expect("a clock in a year from 1970 on"),
    ))
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the civil date, in the proleptic Gregorian
/// calendar.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * i64::from((month + 9) % 12) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `since_epoch` as the UTC time a `clock` line writes,
/// `YYYY-MM-DDTHH:MM:SSZ`, which Git also reads.
pub(super) fn utc_text(since_epoch: Duration) -> String {
    let seconds = i64::try_from(since_epoch.as_secs()).expect("a time before the year 2554");
    let (days, second_of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second_of_day / 3600,
        second_of_day / 60 % 60,
        second_of_day % 60
    )
}

fn one<'a>(words: &'a [String], form: &str) -> Parsed<&'a String> {
    match words {
        [word] => Ok(word),
        _ => Err(format!("write `{form}`")),
    }
}

fn switch(word: &str) -> Parsed<bool> {
    match word {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("{word} is neither on nor off")),
    }
}

fn number<T: std::str::FromStr>(word: &str) -> Parsed<T> {
    word.parse()
        .map_err(|_| format!("{word} is no whole number in range"))
}

fn pair(word: &str) -> Parsed<(f64, f64)> {
    let (x, y) = word
        .split_once(',')
        .ok_or_else(|| format!("{word} is no X,Y point"))?;
    let coordinate = |value: &str| {
        value
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .ok_or_else(|| format!("{word} is no X,Y point"))
    };
    Ok((coordinate(x)?, coordinate(y)?))
}

/// The longest duration one script line may name, in seconds (one hour).
const MAX_DURATION_SECONDS: f64 = 3600.0;

/// `250ms`, `1.5s` or `2s`, from `0s` to [`MAX_DURATION_SECONDS`] (3600 s).
pub(super) fn duration(word: &str) -> Parsed<Duration> {
    let (value, divisor) = if let Some(value) = word.strip_suffix("ms") {
        (value, 1000.0)
    } else if let Some(value) = word.strip_suffix('s') {
        (value, 1.0)
    } else {
        return Err(format!("{word} is no duration: write 250ms or 1.5s"));
    };
    let parsed = value
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| format!("{word} is no duration: write 250ms or 1.5s"))?;
    let seconds = parsed / divisor;
    if !(0.0..=MAX_DURATION_SECONDS).contains(&seconds) {
        return Err(format!(
            "{word} ({seconds}s) is out of range: a duration is 0s to {MAX_DURATION_SECONDS}s"
        ));
    }
    Ok(if seconds == 0.0 {
        Duration::ZERO
    } else {
        Duration::from_secs_f64(seconds)
    })
}

/// The most real time a recording may be given: the pool's longest run.
pub(super) const LONGEST_TIME_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

/// A recording's time limit, in whole hours (`3h`) or minutes (`90min`),
/// from a minute to [`LONGEST_TIME_LIMIT`]. `scripts/footage.py` reads the
/// same words.
pub(super) fn time_limit(word: &str) -> Parsed<Duration> {
    let refused = || format!("{word} is no time limit: write 3h or 90min, at most 24h");
    let (value, unit) = if let Some(value) = word.strip_suffix("min") {
        (value, 60)
    } else if let Some(value) = word.strip_suffix('h') {
        (value, 60 * 60)
    } else {
        return Err(refused());
    };
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(refused());
    }
    let limit = value
        .parse::<u64>()
        .ok()
        .and_then(|value| value.checked_mul(unit))
        .map(Duration::from_secs)
        .filter(|limit| !limit.is_zero() && *limit <= LONGEST_TIME_LIMIT)
        .ok_or_else(refused)?;
    Ok(limit)
}

/// Words separated by spaces, a double-quoted word keeping its spaces and
/// `\"`/`\\` escapes, and nothing from an unquoted `#` on.
fn split(line: &str) -> Parsed<Vec<String>> {
    let mut words = Vec::new();
    let mut characters = line.chars().peekable();
    loop {
        while characters.next_if(|c| c.is_whitespace()).is_some() {}
        match characters.peek() {
            None | Some('#') => return Ok(words),
            Some('"') => {
                characters.next();
                let mut word = String::new();
                loop {
                    match characters.next() {
                        None => return Err("a quotation is never closed".into()),
                        Some('"') => break,
                        Some('\\') => match characters.next() {
                            Some(escaped @ ('"' | '\\')) => word.push(escaped),
                            Some('n') => word.push('\n'),
                            Some('t') => word.push('\t'),
                            _ => return Err("write \\\", \\\\, \\n or \\t inside quotes".into()),
                        },
                        Some(other) => word.push(other),
                    }
                }
                words.push(word);
            }
            Some(_) => {
                let mut word = String::new();
                while let Some(c) = characters.next_if(|c| !c.is_whitespace()) {
                    word.push(c);
                }
                words.push(word);
            }
        }
    }
}
