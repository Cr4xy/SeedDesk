//! Settings' **Displays** page asking for, and changing, what the desktop's own Displays & Power
//! panel shows about displays and their colors.
//!
//! The service is `display_settings`, version 1, for the Settings application alone:
//!
//! - `{"operation": "query"}` answers the whole [`Snapshot`].
//! - `{"operation": "stage_displays", "draft": …, "display": …, "edit": {"edit": …}}` makes one
//!   [`Edit`] in an arrangement that is not in use yet, with the functions the panel's own rows
//!   press. The answer is the arrangement after it and what each display offers then. The draft
//!   is Settings' to keep and to send back unread; without one the arrangement in use is the start.
//! - `{"operation": "apply_displays", "draft": …}` tries a staged arrangement.
//! - `{"operation": "set_color", …}`, `{"operation": "import_icc", "display": …, "path": …}` and
//!   `{"operation": "remove_icc", "display": …}` try other colors.
//!
//! Whatever is tried stands only until the desktop's own question is answered with Keep.
//! `settling` stands until then, and while a change is being saved or a profile is being read.
//! `refused` gives a reason in the person's language, and nothing has changed.

use super::*;
use seeddesk_core::desktop_protocol::{DisplayMonitorIdentity, PhysicalOutputTarget};

pub(super) const SERVICE: &str = "display_settings";
const VERSION: u32 = 1;
/// The scales offered are this many percent apart.
const SCALE_STEP: usize = 25;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Query {
        service: String,
        version: u32,
    },
    StageDisplays {
        service: String,
        version: u32,
        #[serde(default)]
        draft: Option<Draft>,
        display: String,
        edit: Edit,
    },
    ApplyDisplays {
        service: String,
        version: u32,
        draft: Draft,
    },
    SetColor {
        service: String,
        version: u32,
        mode: NightLightMode,
        kelvin: u16,
        start_minute: u16,
        end_minute: u16,
        temporary: TemporaryColorChoice,
    },
    ImportIcc {
        service: String,
        version: u32,
        display: String,
        /// The bytes of an absolute path, which need not be text.
        path: Vec<u8>,
    },
    RemoveIcc {
        service: String,
        version: u32,
        display: String,
    },
}

/// A staged arrangement. Settings keeps it between two requests and reads nothing in it.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    connectors: Vec<String>,
    /// The arrangement in use when the first edit was made. Over another one nothing is applied.
    base: Vec<PendingDisplay>,
    displays: Vec<PendingDisplay>,
    extend_positions: Vec<(i32, i32)>,
}

#[derive(Deserialize)]
#[serde(tag = "edit", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Enabled { on: bool },
    Primary {},
    Mirror { on: bool },
    Place { side: DisplaySide, beside: String },
    Resolution { width: i32, height: i32 },
    RefreshRate { refresh_mhz: i32 },
    Orientation { orientation: DisplayOrientation },
    Scale { percent: u32 },
    MenuBar { on: bool },
    MenuBarEdge { edge: BarEdge },
    AdaptiveSync { on: bool },
}

#[derive(Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    DisplaySettings {
        version: u32,
        #[serde(flatten)]
        snapshot: Box<Snapshot>,
    },
    Staged {
        version: u32,
        draft: Draft,
        displays: Vec<Display>,
        /// Differs from the arrangement in use.
        changed: bool,
        /// Why it cannot be applied as it stands.
        obstacle: Option<String>,
    },
    Refused {
        version: u32,
        reason: String,
    },
}

#[derive(Serialize)]
struct Snapshot {
    /// Something is being tried, saved or read: ask again soon.
    settling: bool,
    /// How the last change to the displays or their colors ended.
    outcome: Option<DisplayChangeOutcome>,
    /// What is wrong now, in the person's language.
    problems: Vec<String>,
    /// Every connected display, in the panel's own order.
    displays: Vec<Display>,
    color: Color,
}

#[derive(Serialize)]
struct Display {
    connector: String,
    /// The monitor's maker and model as it states them, where it does.
    monitor: Option<Monitor>,
    enabled: bool,
    primary: bool,
    mirrored: bool,
    /// Where it stands on the desktop and how much of it it shows.
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    /// A display it stands directly beside, the primary one first.
    place: Option<Place>,
    resolution: Resolution,
    resolutions: Vec<Resolution>,
    refresh_mhz: i32,
    /// The refresh rates it offers at its resolution.
    refresh_rates: Vec<i32>,
    orientation: DisplayOrientation,
    orientations: [DisplayOrientation; 4],
    scale_percent: u32,
    scales: Vec<u32>,
    menu_bar: bool,
    menu_bar_edge: BarEdge,
    /// None where it has no menu bar of its own.
    menu_bar_edges: Vec<BarEdge>,
    adaptive_sync: bool,
    adaptive_sync_available: bool,
    /// Adaptive sync is on and the display would not do it.
    adaptive_sync_refused: bool,
}

#[derive(Serialize)]
struct Monitor {
    manufacturer: String,
    product_code: u16,
}

#[derive(Serialize)]
struct Place {
    side: DisplaySide,
    beside: String,
}

#[derive(Clone, Copy, PartialEq, Serialize)]
struct Resolution {
    width: i32,
    height: i32,
}

#[derive(Serialize)]
struct Color {
    mode: NightLightMode,
    kelvin: u16,
    lowest_kelvin: u16,
    highest_kelvin: u16,
    start_minute: u16,
    end_minute: u16,
    temporary: TemporaryColorChoice,
    /// The colors are warmer now.
    warm: bool,
    /// The display whose new profile is being read.
    importing: Option<String>,
    profiles: Vec<Profile>,
}

/// The color profile of one display that is on.
#[derive(Serialize)]
struct Profile {
    display: String,
    /// What the profile calls itself.
    name: Option<String>,
    /// The monitor does not say which one it is, so a profile lasts for this session.
    session_only: bool,
    /// What is known about the colors it shows, in the person's language.
    status: String,
}

fn refused(request: u64, reason: impl Into<String>) -> DesktopAction {
    json_service_reply(
        request,
        Reply::Refused {
            version: VERSION,
            reason: reason.into(),
        },
    )
}

pub(super) fn refuse(request: u64) -> DesktopAction {
    refused(request, ui_static("Only Settings can change these."))
}

/// Answered only for the Settings application, which the broker names.
pub(super) fn handle(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let call = decode_service_call::<Request>(body, descriptor, |call| {
        let (Request::Query { service, version }
        | Request::StageDisplays {
            service, version, ..
        }
        | Request::ApplyDisplays {
            service, version, ..
        }
        | Request::SetColor {
            service, version, ..
        }
        | Request::ImportIcc {
            service, version, ..
        }
        | Request::RemoveIcc {
            service, version, ..
        }) = call;
        service == SERVICE && *version == VERSION
    });
    let Some(call) = call else {
        return refused(
            request,
            ui_static(
                "Settings and the desktop need matching versions. Close and reopen Settings.",
            ),
        );
    };
    let effect = match call {
        Request::Query { .. } => Ok(DesktopAction::None),
        Request::StageDisplays {
            draft,
            display,
            edit,
            ..
        } => {
            return match stage(state, draft, &display, &edit) {
                Ok(staged) => json_service_reply(request, staged),
                Err(reason) => refused(request, reason),
            };
        }
        _ if blocked(state) => {
            return refused(
                request,
                ui_static("The desktop is locked or waiting for an answer."),
            );
        }
        _ if !color_controls_ready(state) => Err(ui_text(
            "The last change to the displays is not finished yet. Try again in a moment.",
        )),
        Request::ApplyDisplays { draft, .. } => apply(state, draft),
        Request::SetColor {
            mode,
            kelvin,
            start_minute,
            end_minute,
            temporary,
            ..
        } => {
            let mut proposal = ColorProposal::in_use(state);
            proposal.preferences = DisplayColorPreferences {
                mode,
                kelvin,
                start_minute,
                end_minute,
                ..proposal.preferences
            };
            proposal.temporary = Some(temporary);
            try_colors(state, proposal)
        }
        Request::ImportIcc { display, path, .. } => color_target(state, &display)
            .and_then(|target| import_color_profile_for_settings(state, target, &path))
            .map(|()| DesktopAction::None),
        Request::RemoveIcc { display, .. } => color_target(state, &display).and_then(|target| {
            let mut proposal = ColorProposal::in_use(state);
            proposal.remove(&target);
            try_colors(state, proposal)
        }),
    };
    let effect = match effect {
        Ok(effect) => effect,
        Err(reason) => return refused(request, reason),
    };
    let reply = Reply::DisplaySettings {
        version: VERSION,
        snapshot: Box::new(snapshot(state, effect != DesktopAction::None)),
    };
    desktop_actions([json_service_reply(request, reply), effect])
}

/// The arrangement in use, as the panel would open on it.
fn in_use(state: &DesktopState) -> Option<DisplaySettings> {
    open_settings(state, 0)
}

fn changed_meanwhile() -> String {
    ui_text("The displays changed in the meantime. Discard your changes to start from what is in use now.")
}

/// The staged arrangement `draft` holds, if its displays are still the connected ones.
fn staged(state: &DesktopState, draft: Draft) -> Result<DisplaySettings, String> {
    let settings = in_use(state).ok_or_else(changed_meanwhile)?;
    if settings.connectors != draft.connectors
        || settings.displays.len() != draft.displays.len()
        || settings.displays != draft.base
    {
        return Err(changed_meanwhile());
    }
    Ok(DisplaySettings {
        displays: draft.displays,
        extend_positions: draft.extend_positions,
        ..settings
    })
}

fn stage(
    state: &DesktopState,
    draft: Option<Draft>,
    display: &str,
    edit: &Edit,
) -> Result<Reply, String> {
    let base = in_use(state).ok_or_else(changed_meanwhile)?.displays;
    let mut settings = match draft {
        Some(draft) => staged(state, draft)?,
        None => in_use(state).ok_or_else(changed_meanwhile)?,
    };
    let find = |settings: &DisplaySettings, name: &str| {
        settings
            .connectors
            .iter()
            .position(|connector| connector == name)
            .ok_or_else(|| ui_text("That device or display is no longer connected."))
    };
    let index = find(&settings, display)?;
    let pending = settings.displays[index];
    let unavailable =
        || ui_text("This display does not offer that. Press Refresh to see what it offers.");
    let edit = match *edit {
        Edit::Enabled { on } => DisplayEdit::Enabled(on),
        Edit::Primary {} => DisplayEdit::Primary,
        Edit::Mirror { on } => DisplayEdit::Mirror(on),
        Edit::Place { side, ref beside } => DisplayEdit::Place {
            side,
            beside: find(&settings, beside)?,
        },
        Edit::Resolution { width, height } => {
            let known = settings_display(state, &settings, index).ok_or_else(unavailable)?;
            DisplayEdit::Mode(
                resolution_choices(known, pending.mode)
                    .into_iter()
                    .find(|mode| (mode.width, mode.height) == (width, height))
                    .ok_or_else(unavailable)?,
            )
        }
        Edit::RefreshRate { refresh_mhz } => DisplayEdit::Mode(DisplayMode {
            refresh_mhz,
            ..pending.mode
        }),
        Edit::Orientation { orientation } => DisplayEdit::Orientation(orientation),
        Edit::Scale { percent } => DisplayEdit::Scale(percent),
        Edit::MenuBar { on } => DisplayEdit::Bar(on),
        Edit::MenuBarEdge { edge } => DisplayEdit::BarEdge(edge),
        Edit::AdaptiveSync { on } => DisplayEdit::AdaptiveSync(on),
    };
    if !edit_display(state, &mut settings, index, edit) {
        return Err(match edit {
            DisplayEdit::Enabled(false) => ui_text("Keep at least one display on."),
            DisplayEdit::Place { .. } => ui_text(
                "The displays cannot stand like that without a gap. Move another one first.",
            ),
            _ => unavailable(),
        });
    }
    Ok(Reply::Staged {
        version: VERSION,
        displays: displays(state, &settings),
        changed: settings.displays != base,
        obstacle: obstacle(state, &settings),
        draft: Draft {
            connectors: settings.connectors,
            base,
            displays: settings.displays,
            extend_positions: settings.extend_positions,
        },
    })
}

/// Why the broker would not take a staged arrangement, or why the panel could not be reached
/// after it.
fn obstacle(state: &DesktopState, settings: &DisplaySettings) -> Option<String> {
    if applicable_configuration(state, settings).is_some() || !display_settings_editable(state) {
        return None;
    }
    let primary = settings
        .displays
        .iter()
        .find(|display| display.enabled && display.primary);
    Some(ui_text(match primary {
        None => "Keep at least one display on.",
        Some(primary) if settings_layout(primary.shell_output()).is_none() => {
            "The primary display would be too small. Choose a larger resolution, a smaller scale or another primary display."
        }
        Some(_) => "The displays cannot be used like this. Discard your changes and try again.",
    }))
}

fn apply(state: &mut DesktopState, draft: Draft) -> Result<DesktopAction, String> {
    let settings = staged(state, draft)?;
    if let Some(reason) = obstacle(state, &settings) {
        return Err(reason);
    }
    let cancelled = cancel_color_import(state);
    let applied = apply_display_settings(state, &settings).ok_or_else(|| {
        ui_text("The displays cannot be used like this. Discard your changes and try again.")
    })?;
    Ok(desktop_actions([cancelled, applied]))
}

/// The monitor whose colors can be changed: one that is on.
fn color_target(state: &DesktopState, display: &str) -> Result<PhysicalOutputTarget, String> {
    state
        .displays
        .iter()
        .find(|known| known.name == display)
        .ok_or_else(|| ui_text("That device or display is no longer connected."))?
        .physical_target()
        .ok_or_else(|| {
            ui_text(
                "Physical monitor information is unavailable. Reconnect the display and try again.",
            )
        })
}

fn try_colors(state: &mut DesktopState, proposal: ColorProposal) -> Result<DesktopAction, String> {
    let before = ColorProposal::in_use(state);
    let temporary = temporary_choice(state);
    if proposal.preferences == before.preferences
        && proposal.session == before.session
        && proposal.temporary.is_none_or(|choice| choice == temporary)
    {
        return Ok(DesktopAction::None);
    }
    let color = &generation_state(state).display_color;
    if color.import_busy || color.imported.is_some() || color_profile_question_open(state) {
        return Err(ui_text(
            "Another color profile is still being read. Try again in a moment.",
        ));
    }
    let tried = propose_color(state, proposal)?;
    update_generation_state(state, |generation| {
        generation.display_color.notice = None;
    });
    Ok(tried)
}

/// The choice that stands until the schedule's next start or end.
fn temporary_choice(state: &DesktopState) -> TemporaryColorChoice {
    let generation = generation_state(state);
    let standing = generation
        .display_color
        .temporary
        .as_ref()
        .filter(|temporary| {
            generation
                .clock
                .is_some_and(|time| temporary.valid_at(time))
        });
    match standing {
        None => TemporaryColorChoice::Follow,
        Some(temporary) if temporary.enabled => TemporaryColorChoice::On,
        Some(_) => TemporaryColorChoice::Off,
    }
}

fn problems(state: &DesktopState) -> Vec<String> {
    let generation = generation_state(state);
    let color = &generation.display_color;
    let change = match state.display_change {
        DisplayChange::Finished { id, outcome } => match outcome {
            DisplayChangeOutcome::SaveFailed if color.save_failed_id == id => None,
            DisplayChangeOutcome::SaveFailed => {
                Some("The display settings are in use, but could not be saved.")
            }
            DisplayChangeOutcome::RecoveryFailed => {
                Some("Some displays could not be restored. Check their cables and try again.")
            }
            _ => None,
        },
        _ => None,
    };
    let unread = generation.preferences_read_error.is_some().then_some(
        "Your saved desktop settings could not be read, so changes made here may not be kept. Open Warnings in the bar to try again.",
    );
    // With something staged in the panel, the notice is about that.
    let notice = color.notice.as_deref().filter(|_| !color.staged());
    unread
        .into_iter()
        .chain(change)
        .chain(notice)
        .map(ui_text)
        .collect()
}

/// `asked` is true for the answer to a change the broker has yet to hear of.
fn snapshot(state: &DesktopState, asked: bool) -> Snapshot {
    let color = &generation_state(state).display_color;
    let importing = (color.import_for_settings || color.imported.is_some())
        && (color.import_busy || color.imported.is_some());
    Snapshot {
        settling: asked
            || importing
            || !color_controls_ready(state) && !generation_state(state).locked(),
        outcome: match state.display_change {
            DisplayChange::Finished { outcome, .. } if !asked => Some(outcome),
            _ => None,
        },
        problems: problems(state),
        displays: in_use(state).map_or_else(Vec::new, |settings| displays(state, &settings)),
        color: colors(state, importing),
    }
}

fn displays(state: &DesktopState, settings: &DisplaySettings) -> Vec<Display> {
    (0..settings.displays.len())
        .filter_map(|index| describe(state, settings, index))
        .collect()
}

fn describe(state: &DesktopState, settings: &DisplaySettings, index: usize) -> Option<Display> {
    let display = settings_display(state, settings, index)?;
    let pending = *settings.displays.get(index)?;
    let shown = pending.rectangle();
    let size = |mode: DisplayMode| Resolution {
        width: mode.width,
        height: mode.height,
    };
    let edges = if bar_edge_offered(pending) {
        pending.bar_edge_choices()
    } else {
        Vec::new()
    };
    let largest = max_scale_percent(turned_mode(pending));
    let mut scales: Vec<u32> = (MIN_DISPLAY_SCALE_PERCENT..=largest)
        .step_by(SCALE_STEP)
        .chain([pending.scale_percent])
        .collect();
    scales.sort_unstable();
    scales.dedup();
    let mut refresh_rates: Vec<i32> = refresh_choices(display, pending.mode)
        .iter()
        .map(|mode| mode.refresh_mhz)
        .collect();
    refresh_rates.dedup();
    Some(Display {
        connector: display.name.clone(),
        monitor: display
            .physical
            .as_ref()
            .and_then(|physical| match &physical.monitor {
                DisplayMonitorIdentity::Edid {
                    manufacturer,
                    product_code,
                    ..
                } => Some(Monitor {
                    manufacturer: manufacturer.clone(),
                    product_code: *product_code,
                }),
                DisplayMonitorIdentity::Unknown { .. } => None,
            }),
        enabled: pending.enabled,
        primary: pending.primary,
        mirrored: pending.mirrored,
        x: shown.x,
        y: shown.y,
        width: shown.width,
        height: shown.height,
        place: place(settings, index),
        resolution: size(pending.mode),
        resolutions: resolution_choices(display, pending.mode)
            .into_iter()
            .map(size)
            .collect(),
        refresh_mhz: pending.mode.refresh_mhz,
        refresh_rates,
        orientation: pending.orientation,
        orientations: ORIENTATIONS,
        scale_percent: pending.scale_percent,
        scales,
        menu_bar: pending.bar,
        menu_bar_edge: pending.shown_bar_edge(),
        menu_bar_edges: edges,
        adaptive_sync: pending.adaptive_sync == DisplayAdaptiveSync::Fullscreen,
        adaptive_sync_available: adaptive_sync_available(display),
        adaptive_sync_refused: pending.adaptive_sync == DisplayAdaptiveSync::Fullscreen
            && display.adaptive_sync_state == DisplayAdaptiveSyncState::Refused,
    })
}

fn place(settings: &DisplaySettings, index: usize) -> Option<Place> {
    if settings.displays.iter().any(|display| display.mirrored) {
        return None;
    }
    let standing = enabled_pending_rectangles(&settings.displays);
    let (_, own) = *standing.iter().find(|(other, _)| *other == index)?;
    let mut others: Vec<_> = standing
        .into_iter()
        .filter(|(other, _)| *other != index)
        .collect();
    others.sort_by_key(|(other, _)| !settings.displays[*other].primary);
    others.into_iter().find_map(|(other, rectangle)| {
        DisplaySide::between(own, rectangle).map(|side| Place {
            side,
            beside: settings.connectors[other].clone(),
        })
    })
}

fn colors(state: &DesktopState, importing: bool) -> Color {
    let generation = generation_state(state);
    let color = &generation.display_color;
    let in_use = ColorProposal::in_use(state);
    let preferences = &in_use.preferences;
    let profiles = state
        .displays
        .iter()
        .filter_map(|display| {
            let target = display.physical_target()?;
            Some(Profile {
                display: display.name.clone(),
                name: in_use.profile_for(&target).map(color_profile_label),
                session_only: target.monitor_fingerprint.is_none(),
                status: color_application_label(state, Some(display)),
            })
        })
        .collect();
    Color {
        mode: preferences.mode,
        kelvin: preferences.kelvin,
        lowest_kelvin: MIN_NIGHT_KELVIN,
        highest_kelvin: MAX_NIGHT_KELVIN,
        start_minute: preferences.start_minute,
        end_minute: preferences.end_minute,
        temporary: temporary_choice(state),
        warm: preferences.effective(generation.clock, color.temporary.as_ref()),
        importing: importing
            .then(|| {
                color
                    .import_target
                    .as_ref()
                    .map(|target| target.name.clone())
            })
            .flatten(),
        profiles,
    }
}
