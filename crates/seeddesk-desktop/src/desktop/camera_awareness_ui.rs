//! Whether a camera or microphone is in use, from the media server, PipeWire,
//! and the kernel's device checks.
//!
//! While the media server reports a running camera, and for about three
//! seconds after any camera start, a plate above the bar on every display says
//! "Camera in use", whether or not the program using it has a window on
//! screen. The plate names no program and no stream count: PipeWire runs both
//! the camera's own node and the program's stream (both can carry the Camera
//! role), and neither reliably carries the program's name. Pressing the plate
//! opens a panel listing every currently running stream the server reports, a
//! page at a time.
//!
//! While the kernel says a camera device is open and the media server lists
//! none, the plate shows in amber ("A camera is open"); it names no program
//! because the kernel's reference count cannot say who opened the device. While
//! the kernel check cannot run, or while a program holds camera access through
//! the camera portal and nothing is being watched, the plate warns in amber
//! ("Camera use cannot be fully checked" or "Camera use cannot be checked") and
//! opens the same panel. The plate stays dark only when the media server lists
//! nothing and the kernel says every camera device is closed.
//!
//! Owner names, IDs and process numbers in the panel are what the server was
//! told, not who is proven to be asking. The facts all come from
//! [`camera_awareness`]; this module only places and draws them and answers
//! presses on its own controls, and its open/closed and page state is
//! presentation alone.
//!
//! The same stack carries a "Microphone in use" plate on every display where
//! the bar's microphone mark cannot be seen: the bar is not drawn, covered by a
//! fullscreen window or opaque sheet, veiled by a program's question, hidden,
//! has no room, folds its status group into one button, or places the
//! microphone mark outside its display or under a camera, sharing or power
//! plate. It follows the bar's own dot ([`status_microphone_dot`]), red or
//! amber, names no program, because a stream's owner name is only what the
//! program told the sound server, and takes no input, so a press passes
//! through to the window under it.
//!
//! On the lock screen and in front of the password, display, screenshot and
//! shutdown questions and every veiled program question, the camera,
//! microphone and screen-sharing plates stand as signs only: nameless, with no
//! Details or Stop button, no panel, and no reaction to the pointer, because
//! whoever stands at a locked machine must not learn which program is running,
//! and because a program's name is text that program chose and must not stand
//! in front of a question SeedDesk asks.

use super::*;
use seeddesk_ui::appearance::skin;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CameraAwarenessTarget {
    /// The plate above the bar on one display, which opens or closes the
    /// panel there.
    Indicator {
        output: usize,
    },
    /// Ask the observer to connect and read the media server again. Offered
    /// only while the observer says it can.
    CheckAgain,
    PreviousPage,
    NextPage,
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CameraIndicatorRow {
    pub(super) output: usize,
    pub(super) rectangle: Rect,
    /// The part of the plate that reads Details or Hide.
    pub(super) details: Rect,
    pub(super) label: String,
    /// Whether a running camera stream is reported, rather than a gap in
    /// what can be seen.
    pub(super) live: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CameraPanelRow {
    pub(super) rectangle: Rect,
    /// Who the server says owns the stream.
    pub(super) title: String,
    /// What the server calls the stream itself.
    pub(super) detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CameraPanelLayout {
    pub(super) output: usize,
    pub(super) panel: Rect,
    pub(super) title: String,
    /// What the media server reports, or why it cannot be asked.
    pub(super) coverage: Vec<String>,
    /// What the kernel says when a camera device is open unlisted or unchecked.
    pub(super) device_note: Vec<String>,
    /// What this panel cannot see, said every time it is open.
    pub(super) caveat: Vec<String>,
    pub(super) text_x: i32,
    pub(super) coverage_y: i32,
    pub(super) device_note_y: i32,
    pub(super) caveat_y: i32,
    pub(super) rows: Vec<CameraPanelRow>,
    pub(super) empty: Option<(String, i32)>,
    pub(super) page: Option<(String, i32)>,
    pub(super) first: usize,
    pub(super) total: usize,
    pub(super) page_size: usize,
    pub(super) previous: Option<Rect>,
    pub(super) next: Option<Rect>,
    pub(super) check_again: Rect,
    pub(super) can_retry: bool,
    pub(super) close: Rect,
}

/// One "Microphone in use" plate, standing in for the bar's microphone mark on
/// a display where that mark cannot be seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MicrophonePlate {
    pub(super) output: usize,
    pub(super) rectangle: Rect,
    pub(super) dot: MicrophoneDot,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CameraAwarenessLayout {
    pub(super) indicators: Vec<CameraIndicatorRow>,
    pub(super) panel: Option<CameraPanelLayout>,
    pub(super) microphone: Vec<MicrophonePlate>,
}

/// Whether the panel is open, on which display, and which stream its page
/// starts at. Presentation alone: never restored and never a fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CameraAwarenessView {
    open: bool,
    output: usize,
    first: usize,
}

thread_local! {
    static CAMERA_VIEW: RefCell<CameraAwarenessView> = const {
        RefCell::new(CameraAwarenessView { open: false, output: 0, first: 0 })
    };
    /// Buttons pressed on camera controls, so their releases end there too
    /// rather than reaching whatever is underneath.
    static CAMERA_BUTTONS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

const CAMERA_PANEL_WIDTH: i32 = 420;
const CAMERA_PANEL_PADDING: i32 = 12;
const CAMERA_PANEL_GAP: i32 = 6;
const CAMERA_PANEL_PAGE_LIMIT: usize = 8;
const CAMERA_PANEL_BUTTON_WIDTH: i32 = 96;
const CAMERA_COVERAGE_LINES: usize = 4;
const CAMERA_DEVICE_NOTE_LINES: usize = 4;
const CAMERA_CAVEAT_LINES: usize = 5;
const CAMERA_PANEL_CAVEAT: &str = "Cameras used through the media server are listed here by name. \
     A program that opens a camera itself is shown only as 'A camera is open'. \
     Names are what each program told the server about itself.";

/// Closes the panel and forgets its page, as a restored desktop starts.
pub(super) fn reset_camera_awareness_view() {
    CAMERA_VIEW.with(|view| {
        *view.borrow_mut() = CameraAwarenessView {
            open: false,
            output: 0,
            first: 0,
        };
    });
    CAMERA_BUTTONS.with(|buttons| buttons.borrow_mut().clear());
}

/// The name a running stream's owner goes by, as the server was told it.
fn owner_name(node: &crate::camera::RunningCameraNode) -> String {
    node.owner
        .application_name
        .as_deref()
        .or(node.owner.application_id.as_deref())
        .filter(|name| !name.trim().is_empty())
        .map_or_else(|| "A program that gave no name".to_owned(), str::to_owned)
}

/// What the plate above the bar says, and whether a camera is reported in use
/// rather than open unlisted or uncheckable.
pub(super) fn camera_plate(state: &DesktopState) -> Option<(String, bool)> {
    let model = camera_awareness();
    if !model.snapshot.running.is_empty() || model.snapshot.recent {
        Some(("Camera in use".to_owned(), true))
    } else if model.devices_open {
        Some(("A camera is open".to_owned(), false))
    } else if model.devices_unchecked {
        Some(("Camera use cannot be fully checked".to_owned(), false))
    } else if !model.snapshot.covered()
        && generation_state(state)
            .camera
            .remote_claims()
            .next()
            .is_some()
    {
        Some(("Camera use cannot be checked".to_owned(), false))
    } else {
        None
    }
}

/// Whether a camera privacy sign stands now, and whether it is a live use
/// (`true`) rather than an unlisted opening or uncheckable state (`false`).
pub(super) fn camera_sign(state: &DesktopState) -> Option<bool> {
    camera_plate(state).map(|(_, live)| live)
}

fn device_note_text(model: &CameraAwarenessModel) -> Option<String> {
    let mut parts = Vec::new();
    if model.devices_open && model.snapshot.running.is_empty() {
        parts.push(
            "A camera is open, but the media server lists no use of it. \
             SeedDesk cannot tell which program opened it.",
        );
    }
    if model.devices_unchecked {
        parts.push("SeedDesk cannot fully check camera use.");
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn coverage_text(model: &CameraAwarenessModel) -> String {
    match &model.status {
        CameraAwarenessStatus::Unknown => {
            "SeedDesk has not heard from the media server yet.".to_owned()
        }
        CameraAwarenessStatus::Discovering => {
            "Checking with the media server. Streams it reported before are still listed."
                .to_owned()
        }
        CameraAwarenessStatus::Observed {
            running_nodes,
            unreadable_nodes,
        } => {
            let running = match running_nodes {
                1 => "The media server reports 1 running camera stream.".to_owned(),
                count => format!("The media server reports {count} running camera streams."),
            };
            match unreadable_nodes {
                0 => running,
                1 => format!("{running} The state of 1 more could not be read."),
                count => format!("{running} The state of {count} more could not be read."),
            }
        }
        CameraAwarenessStatus::Unavailable { reason } => {
            format!("Camera use cannot be checked: {reason}")
        }
    }
}

/// Full diagnostic prose can span several bounded labels. Keep every word
/// rather than making a single overlong hierarchy level or cutting its caveat.
fn camera_text_labels(text: &str) -> Vec<String> {
    let mut labels = Vec::new();
    let mut remaining = text.trim();
    while !remaining.is_empty() {
        let end = remaining
            .char_indices()
            .nth(MAX_WIDGET_LABEL_CHARS)
            .map_or(remaining.len(), |(offset, _)| offset);
        let end = if end < remaining.len() {
            remaining[..end]
                .rfind(char::is_whitespace)
                .filter(|offset| *offset > 0)
                .unwrap_or(end)
        } else {
            end
        };
        labels.push(remaining[..end].trim_end().to_owned());
        remaining = remaining[end..].trim_start();
    }
    labels
}

/// Whether privacy plates appear only as nameless, press-free signs: on the
/// lock screen, in front of the password, display, screenshot and shutdown
/// questions, and in front of every veiled program question.
pub(super) fn signs_only(state: &DesktopState, generation: &GenerationState) -> bool {
    curtain_modal_active(state, generation)
        || generation.snip.is_some()
        || matches!(generation.shutdown, Some(ShutdownState::Confirmation(_)))
        || program_question_veiled(state)
}

/// Must match compose_scene_drawing and compose_desktop branch/overlay order so bar visibility
/// stays in sync.
fn bar_drawn(state: &DesktopState, generation: &GenerationState) -> bool {
    !(generation.locked()
        || matches!(generation.shutdown, Some(ShutdownState::Confirmation(_)))
        || snip_holds_picture(state, generation)
        || (generation.authentication.is_some() && !display_confirmation_visible(state)))
}

/// Places each display's plate above its share plates or bar (or screen bottom if no bar), clear of
/// the on-screen keyboard and, on the ordinary desktop, clear of an open settings panel.
fn indicator_rows(
    state: &DesktopState,
    generation: &GenerationState,
    label: &str,
    live: bool,
    signs: bool,
) -> Vec<CameraIndicatorRow> {
    let bar = bar_drawn(state, generation);
    let shares = portal_indicator_rows(state);
    let shell = shell_outputs(state);
    let keyboard = scene_keyboard::drawn_keyboard_panel_on(state);
    let (settings, time, calendar) = if signs {
        (None, None, None)
    } else {
        (
            settings_output(state).and_then(|(output, shell)| {
                settings_layout(shell).map(|layout| (output, layout.panel))
            }),
            time_settings_layout(state).map(|(settings, panel, _)| (settings.output, panel)),
            calendar_output(state).and_then(|(output, shell)| {
                calendar_layout(shell).map(|layout| (output, layout.panel))
            }),
        )
    };
    // Avoid the real panels above. The indicator itself uses the same
    // built-in margin as the sharing controls it stacks above.
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let fitted = text_width(detail_font(), label) + 26;
    state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .filter(|(index, _)| {
            state
                .displays
                .get(*index)
                .is_none_or(|display| display.mirror_of.is_none())
        })
        .map(|(index, bounds)| {
            let area = if bar {
                shell.get(index).copied().map_or(bounds, clear_of_shown_bar)
            } else {
                bounds
            };
            let mut base_bottom = area.bottom();
            if let Some((_, kb_panel)) = keyboard.filter(|(kb_output, _)| *kb_output == index) {
                base_bottom = base_bottom.min(kb_panel.y);
            }
            let top = shares
                .iter()
                .filter(|row| row.output.index(state) == Some(index))
                .map(|row| row.rectangle.y)
                .min()
                .map_or(base_bottom, |y| y.min(base_bottom));
            let width = if signs {
                fitted
                    .min(PORTAL_INDICATOR_MAX_WIDTH)
                    .min((area.width - 8).max(1))
            } else {
                (area.width - 8).clamp(1, PORTAL_INDICATOR_MAX_WIDTH)
            };
            let mut rectangle = Rect {
                x: area.right() - width - 4,
                y: top - PORTAL_INDICATOR_GAP - PORTAL_INDICATOR_HEIGHT,
                width,
                height: PORTAL_INDICATOR_HEIGHT,
            };
            for (_, panel) in [settings, time, calendar]
                .into_iter()
                .flatten()
                .filter(|(output, _)| *output == index)
            {
                if !overlaps(rectangle, panel) {
                    continue;
                }
                let above = Rect {
                    y: panel.y - PORTAL_INDICATOR_GAP - rectangle.height,
                    ..rectangle
                };
                let beside = Rect {
                    x: panel.x - PORTAL_INDICATOR_GAP - rectangle.width,
                    ..rectangle
                };
                // Keep the truthful plate visible without covering the open
                // panel's real Apply, Close or time controls.
                if rectangle_fits(above, bounds) {
                    rectangle = above;
                } else if rectangle_fits(beside, bounds) {
                    rectangle = beside;
                }
            }
            let details = if signs {
                Rect {
                    x: rectangle.right(),
                    width: 0,
                    ..rectangle
                }
            } else {
                Rect {
                    x: rectangle.right() - PORTAL_INDICATOR_STOP_WIDTH.min(rectangle.width),
                    width: PORTAL_INDICATOR_STOP_WIDTH.min(rectangle.width),
                    ..rectangle
                }
            };
            CameraIndicatorRow {
                output: index,
                rectangle,
                details,
                label: label.to_owned(),
                live,
            }
        })
        .collect()
}

/// Must run outside TrustedSurface to inspect the drawn themed bar layout, while mark_half uses the
/// built-in scope.
fn microphone_mark_hidden(
    output: ShellOutput,
    mark_half: i32,
    plates: impl IntoIterator<Item = Rect>,
) -> bool {
    if !output.shows_bar() {
        return true;
    }
    let Some(StatusArea::Group(group)) = bar_status(output).status else {
        return true;
    };
    let Some((_, slot)) = status_button_rects(output.edge, group, output.status)
        .into_iter()
        .find(|(button, _)| *button == SystemButton::Microphone)
    else {
        return true;
    };
    if !rectangle_fits(slot, output.rectangle) {
        return true;
    }
    let (cx, cy) = box_center(slot);
    let mark = Rect {
        x: cx - mark_half,
        y: cy - mark_half,
        width: mark_half * 2,
        height: mark_half * 2,
    };
    plates.into_iter().any(|plate| overlaps(mark, plate))
}

/// Must not query keyboard layout so camera_awareness_overlay_visible can run inside
/// InteractionRoute::of without a routing cycle.
fn any_microphone_plate_visible(state: &DesktopState, generation: &GenerationState) -> bool {
    if status_microphone_dot().is_none() {
        return false;
    }
    let bar = bar_drawn(state, generation);
    let mark_always_hidden = !bar || program_question_veiled(state);
    let non_mirrored = |index: usize| {
        state
            .displays
            .get(index)
            .is_none_or(|display| display.mirror_of.is_none())
    };
    if mark_always_hidden {
        return (0..state.outputs.len()).any(non_mirrored);
    }
    let shell = shell_outputs(state);
    let shares = portal_indicator_rows(state);
    let power = power_notice_rectangle(state);
    let mark_half = {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        status_mark_half()
    };
    (0..state.outputs.len())
        .filter(|&index| non_mirrored(index))
        .any(|index| {
            let Some(output) = shell.get(index).copied() else {
                return false;
            };
            let covering = shares
                .iter()
                .filter(|row| row.output.index(state) == Some(index))
                .map(|row| row.rectangle)
                .chain(
                    power
                        .filter(|(power_output, _)| *power_output == index)
                        .map(|(_, rectangle)| rectangle),
                );
            microphone_mark_hidden(output, mark_half, covering)
        })
}

/// Places a "Microphone in use" plate on displays whose bar mic mark is unseen (or every
/// non-mirrored display if no bar or veiled) while the bar rule gives it a dot.
/// Stacks above that display's camera plate, share plates, OSK, or bar/display bottom.
fn microphone_plates(
    state: &DesktopState,
    generation: &GenerationState,
    camera: &[CameraIndicatorRow],
) -> Vec<MicrophonePlate> {
    let Some(dot) = status_microphone_dot() else {
        return Vec::new();
    };
    let bar = bar_drawn(state, generation);
    let mark_always_hidden = !bar || program_question_veiled(state);
    let shell = shell_outputs(state);
    let shares = portal_indicator_rows(state);
    let power = power_notice_rectangle(state);
    let keyboard = scene_keyboard::drawn_keyboard_panel_on(state);
    let label = ui_static("Microphone in use");
    let (fitted, mark_half) = {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        (text_width(detail_font(), label) + 26, status_mark_half())
    };
    state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .filter(|(index, _)| {
            state
                .displays
                .get(*index)
                .is_none_or(|display| display.mirror_of.is_none())
        })
        .filter_map(|(index, bounds)| {
            let output = shell.get(index).copied();
            if !mark_always_hidden {
                let output = output?;
                let covering = camera
                    .iter()
                    .filter(|row| row.output == index)
                    .map(|row| row.rectangle)
                    .chain(
                        shares
                            .iter()
                            .filter(|row| row.output.index(state) == Some(index))
                            .map(|row| row.rectangle),
                    )
                    .chain(
                        power
                            .filter(|(power_output, _)| *power_output == index)
                            .map(|(_, rectangle)| rectangle),
                    );
                if !microphone_mark_hidden(output, mark_half, covering) {
                    return None;
                }
            }
            // Decide visibility using the bar the person actually sees.
            let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
            let area = if bar {
                output.map_or(bounds, clear_of_shown_bar)
            } else {
                bounds
            };
            let mut base_bottom = area.bottom();
            if let Some((_, kb_panel)) = keyboard.filter(|(kb_output, _)| *kb_output == index) {
                base_bottom = base_bottom.min(kb_panel.y);
            }
            let top = camera
                .iter()
                .filter(|row| row.output == index)
                .map(|row| row.rectangle.y)
                .chain(
                    shares
                        .iter()
                        .filter(|row| row.output.index(state) == Some(index))
                        .map(|row| row.rectangle.y),
                )
                .min()
                .map_or(base_bottom, |y| y.min(base_bottom));
            let width = fitted
                .min(PORTAL_INDICATOR_MAX_WIDTH)
                .min((area.width - 8).max(1));
            Some(MicrophonePlate {
                output: index,
                rectangle: Rect {
                    x: area.right() - width - 4,
                    y: top - PORTAL_INDICATOR_GAP - PORTAL_INDICATOR_HEIGHT,
                    width,
                    height: PORTAL_INDICATOR_HEIGHT,
                },
                dot,
            })
        })
        .collect()
}

/// Places camera/mic plates and, outside curtains or questions, the details panel.
/// On lock screens, system prompts, or veiled program questions, shows nameless signs only (no
/// panel or Details button) so locked viewers learn no program names and program text cannot cover
/// SeedDesk questions.
pub(super) fn camera_awareness_layout(state: &DesktopState) -> CameraAwarenessLayout {
    if state.outputs.is_empty() {
        return CameraAwarenessLayout::default();
    }
    let generation = generation_state(state);
    let signs = signs_only(state, &generation);
    let model = camera_awareness();
    let indicators = camera_plate(state)
        .map(|(label, live)| indicator_rows(state, &generation, &label, live, signs))
        .unwrap_or_default();
    let view = CAMERA_VIEW.with(|view| *view.borrow());
    let panel = (!signs && view.open)
        .then(|| panel_layout(state, &model, &indicators, view))
        .flatten();
    let microphone = microphone_plates(state, &generation, &indicators);
    CameraAwarenessLayout {
        indicators,
        panel,
        microphone,
    }
}

/// Whether a camera surface needs to stand above application popups. This
/// reads cached facts without laying out the panel on ordinary route queries.
pub(super) fn camera_awareness_overlay_visible(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    if state.outputs.is_empty() || generation.snip.is_some() {
        return false;
    }
    CAMERA_VIEW.with(|view| view.borrow().open)
        || camera_plate(state).is_some()
        || any_microphone_plate_visible(state, &generation)
}

pub(super) const CAMERA_AWARENESS_DRAW: WidgetSite = widget_site!(Draw);

/// Describe the same controls that the camera painter and pointer handler use.
/// The ring and reader both consume this ordinary shell inventory.
pub(super) fn camera_awareness_widget_nodes(state: &DesktopState) -> Option<Vec<WidgetNode>> {
    if signs_only(state, &generation_state(state)) {
        return None;
    }
    let layout = camera_awareness_layout(state);
    let point = state.pointer;
    let source = || vec![CAMERA_AWARENESS_DRAW.source(), widget_source!(HitTest)];
    if let Some(panel) = layout
        .panel
        .as_ref()
        .filter(|panel| panel.panel.contains(point))
    {
        let mut nodes = vec![widget_node(
            &panel.title,
            "dialog",
            false,
            panel.panel,
            source(),
        )];
        let button = if panel.close.contains(point) {
            Some(("Close", true, panel.close))
        } else if panel.check_again.contains(point) {
            Some(("Check again", panel.can_retry, panel.check_again))
        } else if let Some(rectangle) = panel.previous.filter(|rectangle| rectangle.contains(point))
        {
            Some(("Previous", panel.first > 0, rectangle))
        } else {
            panel
                .next
                .filter(|rectangle| rectangle.contains(point))
                .map(|rectangle| {
                    (
                        "Next",
                        panel.first + panel.page_size < panel.total,
                        rectangle,
                    )
                })
        };
        if let Some((label, enabled, rectangle)) = button {
            nodes.push(widget_node(label, "button", enabled, rectangle, source()));
        } else if let Some(row) = panel.rows.iter().find(|row| row.rectangle.contains(point)) {
            nodes.push(widget_node(
                format!("{}: {}", row.title, row.detail),
                "label",
                false,
                row.rectangle,
                source(),
            ));
        } else {
            let last = panel
                .rows
                .first()
                .map_or(panel.check_again.y, |row| row.rectangle.y);
            let rectangle = Rect {
                x: panel.text_x,
                y: panel.coverage_y,
                width: (panel.panel.width - 2 * CAMERA_PANEL_PADDING).max(1),
                height: (last - panel.coverage_y).max(1),
            };
            if rectangle.contains(point) {
                let model = camera_awareness();
                let mut texts = vec![coverage_text(&model)];
                if let Some(note) = device_note_text(&model) {
                    texts.push(note);
                }
                texts.push(CAMERA_PANEL_CAVEAT.to_owned());
                for text in texts {
                    nodes.extend(
                        camera_text_labels(&text)
                            .into_iter()
                            .map(|label| widget_node(label, "label", false, rectangle, source())),
                    );
                }
            }
        }
        return Some(nodes);
    }
    let row = layout
        .indicators
        .iter()
        .find(|row| row.rectangle.contains(point))?;
    let opened = layout
        .panel
        .as_ref()
        .is_some_and(|panel| panel.output == row.output);
    Some(vec![
        widget_node(&row.label, "panel", false, row.rectangle, source()),
        widget_node(
            if opened {
                "Hide camera details"
            } else {
                "Camera details"
            },
            "button",
            true,
            row.rectangle,
            source(),
        ),
    ])
}

fn panel_layout(
    state: &DesktopState,
    model: &CameraAwarenessModel,
    indicators: &[CameraIndicatorRow],
    view: CameraAwarenessView,
) -> Option<CameraPanelLayout> {
    let output = view.output.min(state.outputs.len().checked_sub(1)?);
    let bounds = state.outputs[output];
    // The panel stands over its display's plate, or where the plate would
    // stand once there is nothing left to put on it.
    let anchor = indicators
        .iter()
        .find(|row| row.output == output)
        .map(|row| row.rectangle.y)
        .unwrap_or_else(|| {
            indicator_rows(state, &generation_state(state), "", false, false)
                .into_iter()
                .find(|row| row.output == output)
                .map_or(bounds.bottom(), |row| row.rectangle.bottom())
        });
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let width = (bounds.width - 8).clamp(1, CAMERA_PANEL_WIDTH);
    let inner = (width - 2 * CAMERA_PANEL_PADDING).max(1);
    let coverage = wrapped_text(
        detail_font(),
        &coverage_text(model),
        inner,
        CAMERA_COVERAGE_LINES,
    );
    let device_note = device_note_text(model)
        .map(|text| wrapped_text(detail_font(), &text, inner, CAMERA_DEVICE_NOTE_LINES))
        .unwrap_or_default();
    let caveat = wrapped_text(
        detail_font(),
        CAMERA_PANEL_CAVEAT,
        inner,
        CAMERA_CAVEAT_LINES,
    );
    let detail_height = detail_font().line_height;
    let row_height = body_font().line_height + detail_height + CAMERA_PANEL_GAP;
    let button_height = PORTAL_PICKER_BUTTON_HEIGHT;
    let lines = |count: usize| i32::try_from(count).unwrap_or(i32::MAX / 4) * detail_height;
    let device_note_block = if device_note.is_empty() {
        0
    } else {
        lines(device_note.len()) + CAMERA_PANEL_GAP
    };
    let fixed = 2 * CAMERA_PANEL_PADDING
        + heading_font().line_height
        + CAMERA_PANEL_GAP
        + lines(coverage.len())
        + CAMERA_PANEL_GAP
        + device_note_block
        + lines(caveat.len())
        + CAMERA_PANEL_GAP
        + CAMERA_PANEL_GAP
        + button_height;
    let room = (anchor - CAMERA_PANEL_GAP - bounds.y - 4 - fixed).max(0);
    let total = model.snapshot.running.len();
    let fits = usize::try_from(room / row_height.max(1)).unwrap_or(0);
    // Paging takes a line of its own, so the page is worked out with that
    // line already taken whenever the whole list does not fit without it.
    let paged = total > fits.min(CAMERA_PANEL_PAGE_LIMIT);
    let page_size = if paged {
        usize::try_from((room - button_height - CAMERA_PANEL_GAP).max(0) / row_height.max(1))
            .unwrap_or(0)
            .clamp(1, CAMERA_PANEL_PAGE_LIMIT)
    } else {
        total.max(1)
    };
    let first = view.first.min(total.saturating_sub(page_size));
    let shown = total.saturating_sub(first).min(page_size);
    let list_height = if total == 0 {
        detail_height + CAMERA_PANEL_GAP
    } else {
        i32::try_from(shown).unwrap_or(0) * row_height
    };
    let pager_height = if paged {
        button_height + CAMERA_PANEL_GAP
    } else {
        0
    };
    let height = fixed + list_height + pager_height;
    let panel = Rect {
        x: bounds.right() - width - 4,
        y: (anchor - CAMERA_PANEL_GAP - height).max(bounds.y + 4),
        width,
        height,
    };
    let text_x = panel.x + CAMERA_PANEL_PADDING;
    let coverage_y = panel.y + CAMERA_PANEL_PADDING + heading_font().line_height + CAMERA_PANEL_GAP;
    let device_note_y = coverage_y + lines(coverage.len()) + CAMERA_PANEL_GAP;
    let caveat_y = device_note_y + device_note_block;
    let list_y = caveat_y + lines(caveat.len()) + CAMERA_PANEL_GAP;
    let rows = model
        .snapshot
        .running
        .iter()
        .skip(first)
        .take(shown)
        .enumerate()
        .map(|(index, node)| {
            let title = match node.owner.process_id {
                Some(pid) => format!("{} (process {pid})", owner_name(node)),
                None => owner_name(node),
            };
            let detail = node
                .description
                .as_deref()
                .or(node.name.as_deref())
                .filter(|said| !said.trim().is_empty())
                .unwrap_or("A camera stream with no name")
                .to_owned();
            CameraPanelRow {
                rectangle: Rect {
                    x: text_x,
                    y: list_y + i32::try_from(index).unwrap_or(0) * row_height,
                    width: inner,
                    height: row_height - CAMERA_PANEL_GAP,
                },
                title,
                detail,
            }
        })
        .collect();
    let empty = (total == 0).then(|| {
        let said = match &model.status {
            CameraAwarenessStatus::Observed { .. } => {
                "The media server reports no running camera stream."
            }
            CameraAwarenessStatus::Discovering => "No stream reported yet.",
            CameraAwarenessStatus::Unknown | CameraAwarenessStatus::Unavailable { .. } => {
                "No streams can be listed."
            }
        };
        (said.to_owned(), list_y)
    });
    let buttons_y = panel.bottom() - CAMERA_PANEL_PADDING - button_height;
    let button_width = CAMERA_PANEL_BUTTON_WIDTH
        .min((inner - CAMERA_PANEL_GAP) / 2)
        .max(1);
    let (page, previous, next) = if paged {
        let pager_y = buttons_y - CAMERA_PANEL_GAP - button_height;
        let next = Rect {
            x: panel.right() - CAMERA_PANEL_PADDING - button_width,
            y: pager_y,
            width: button_width,
            height: button_height,
        };
        let previous = Rect {
            x: next.x - CAMERA_PANEL_GAP - button_width,
            ..next
        };
        let said = format!("Streams {}–{} of {total}", first + 1, first + shown);
        (
            Some((said, pager_y + (button_height - detail_height) / 2)),
            Some(previous),
            Some(next),
        )
    } else {
        (None, None, None)
    };
    let close = Rect {
        x: panel.right() - CAMERA_PANEL_PADDING - button_width,
        y: buttons_y,
        width: button_width,
        height: button_height,
    };
    let check_again = Rect {
        x: close.x - CAMERA_PANEL_GAP - button_width,
        ..close
    };
    Some(CameraPanelLayout {
        output,
        panel,
        title: "Camera use".to_owned(),
        coverage,
        device_note,
        caveat,
        text_x,
        coverage_y,
        device_note_y,
        caveat_y,
        rows,
        empty,
        page,
        first,
        total,
        page_size,
        previous,
        next,
        check_again,
        can_retry: model.can_retry,
        close,
    })
}

/// The camera control under a point, if one is offered there. A control that
/// cannot be pressed now is drawn but answers nothing.
pub(super) fn camera_awareness_target_at(
    state: &DesktopState,
    point: Point,
) -> Option<CameraAwarenessTarget> {
    if signs_only(state, &generation_state(state)) {
        return None;
    }
    let layout = camera_awareness_layout(state);
    if let Some(panel) = layout.panel.as_ref() {
        if panel.panel.contains(point) {
            return if panel.close.contains(point) {
                Some(CameraAwarenessTarget::Close)
            } else if panel.can_retry && panel.check_again.contains(point) {
                Some(CameraAwarenessTarget::CheckAgain)
            } else if panel.first > 0 && panel.previous.is_some_and(|r| r.contains(point)) {
                Some(CameraAwarenessTarget::PreviousPage)
            } else if panel.first + panel.page_size < panel.total
                && panel.next.is_some_and(|r| r.contains(point))
            {
                Some(CameraAwarenessTarget::NextPage)
            } else {
                None
            };
        }
    }
    layout
        .indicators
        .iter()
        .find(|row| row.rectangle.contains(point))
        .map(|row| CameraAwarenessTarget::Indicator { output: row.output })
}

/// Whether a point is on a camera plate or the open panel, which a press
/// there belongs to whatever it lands on.
pub(super) fn camera_awareness_claims(state: &DesktopState, point: Point) -> bool {
    if signs_only(state, &generation_state(state)) {
        return false;
    }
    let layout = camera_awareness_layout(state);
    layout
        .indicators
        .iter()
        .any(|row| row.rectangle.contains(point))
        || layout
            .panel
            .as_ref()
            .is_some_and(|panel| panel.panel.contains(point))
}

pub(super) fn activate_camera_awareness(
    state: &DesktopState,
    target: CameraAwarenessTarget,
) -> DesktopAction {
    let page_size = camera_awareness_layout(state)
        .panel
        .map_or(1, |panel| panel.page_size.max(1));
    match target {
        CameraAwarenessTarget::Indicator { output } => {
            CAMERA_VIEW.with(|view| {
                let mut view = view.borrow_mut();
                if view.open && view.output == output {
                    view.open = false;
                } else {
                    *view = CameraAwarenessView {
                        open: true,
                        output,
                        first: 0,
                    };
                }
            });
            DesktopAction::None
        }
        CameraAwarenessTarget::Close => {
            CAMERA_VIEW.with(|view| view.borrow_mut().open = false);
            DesktopAction::None
        }
        CameraAwarenessTarget::PreviousPage => {
            turn_page(page_size, false);
            DesktopAction::None
        }
        CameraAwarenessTarget::NextPage => {
            turn_page(page_size, true);
            DesktopAction::None
        }
        CameraAwarenessTarget::CheckAgain => {
            if camera_awareness().can_retry {
                retry_camera_observation()
            } else {
                DesktopAction::None
            }
        }
    }
}

/// Moves the panel's page one page on or back. The placing holds the page
/// inside the list, so a list that shrank meanwhile shows its last page.
fn turn_page(page_size: usize, toward_later: bool) {
    let total = camera_awareness().snapshot.running.len();
    CAMERA_VIEW.with(|view| {
        let mut view = view.borrow_mut();
        view.first = if toward_later {
            view.first
                .saturating_add(page_size)
                .min(total.saturating_sub(1))
        } else {
            view.first.saturating_sub(page_size)
        };
    });
}

/// A pointer button over the camera controls: the press acts on what it
/// lands on, and its release ends there as well. Answers nothing for a
/// button that is neither over them nor held from a press on them.
pub(super) fn handle_camera_awareness_pointer_button(
    state: &DesktopState,
    button: u32,
    button_state: DesktopPointerButtonState,
) -> Option<DesktopAction> {
    if button_state == DesktopPointerButtonState::Released {
        let held = CAMERA_BUTTONS.with(|buttons| {
            let mut buttons = buttons.borrow_mut();
            let found = buttons.iter().position(|held| *held == button);
            found.map(|index| buttons.remove(index)).is_some()
        });
        return held.then_some(DesktopAction::None);
    }
    if !camera_awareness_claims(state, state.pointer) {
        return None;
    }
    CAMERA_BUTTONS.with(|buttons| {
        let mut buttons = buttons.borrow_mut();
        if !buttons.contains(&button) && buttons.len() < 16 {
            buttons.push(button);
        }
    });
    if button != PRIMARY_POINTER_BUTTON {
        return Some(DesktopAction::None);
    }
    Some(
        camera_awareness_target_at(state, state.pointer).map_or(DesktopAction::None, |target| {
            activate_camera_awareness(state, target)
        }),
    )
}

pub(super) fn scroll_camera_awareness(state: &DesktopState, toward_later: bool) -> bool {
    let Some(panel) = camera_awareness_layout(state).panel else {
        return false;
    };
    if !panel.panel.contains(state.pointer) {
        return false;
    }
    let turns = if toward_later {
        panel.first + panel.page_size < panel.total
    } else {
        panel.first > 0
    };
    if turns {
        turn_page(panel.page_size.max(1), toward_later);
    }
    true
}

fn push_camera_button(
    scene: &mut SceneLayers<'_>,
    state: &DesktopState,
    grid: OutputGrid,
    rectangle: Rect,
    label: &str,
    enabled: bool,
) {
    skin::button(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &shell_theme(),
        area(rectangle),
        &armed_button_look(),
        skin::State::REST
            .disabled(!enabled)
            .hovered(enabled && rectangle.contains(state.pointer)),
    );
    let label = fitted_text(detail_font(), label, (rectangle.width - 8).max(1));
    push_label(
        scene,
        grid,
        detail_font(),
        &label,
        rectangle.x + (rectangle.width - text_width(detail_font(), &label)) / 2,
        rectangle.y + (rectangle.height - detail_font().line_height) / 2,
        if enabled {
            text_rgba()
        } else {
            menu_disabled_text_rgba()
        },
    );
}

/// One "Microphone in use" plate. Its dot is a solid, like the camera plate's,
/// so it survives the lowest detail level.
fn push_microphone_plate(
    scene: &mut SceneLayers<'_>,
    state: &DesktopState,
    plate: &MicrophonePlate,
) {
    let grid = OutputGrid::of(state, plate.output);
    let tone = match plate.dot {
        MicrophoneDot::Recording => recording_rgba(),
        MicrophoneDot::Unsure => shell_rgba(|palette| palette.status.warning),
    };
    skin::dialog(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &shell_theme(),
        area(plate.rectangle),
        &plate_look(portal_indicator_rgba(), tone, Rounding::Medium, Lift::Popup),
    );
    push_solid(
        scene.solids,
        Rect {
            x: plate.rectangle.x + 6,
            y: plate.rectangle.y + (plate.rectangle.height - 8) / 2,
            width: 8,
            height: 8,
        },
        tone,
        false,
    );
    let label = fitted_text(
        detail_font(),
        ui_static("Microphone in use"),
        (plate.rectangle.width - 22).max(1),
    );
    push_label(
        scene,
        grid,
        detail_font(),
        &label,
        plate.rectangle.x + 18,
        plate.rectangle.y + (plate.rectangle.height - detail_font().line_height) / 2,
        text_rgba(),
    );
}

/// Draws ordinary desktop content, including in screenshots and shared frames.
/// Labels use the same cached images as the rest of the shell.
pub(super) fn push_camera_awareness(scene: &mut SceneLayers<'_>, state: &DesktopState) {
    let layout = camera_awareness_layout(state);
    if layout.indicators.is_empty() && layout.microphone.is_empty() && layout.panel.is_none() {
        return;
    }
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let theme = shell_theme();
    let open_on = layout.panel.as_ref().map(|panel| panel.output);
    for row in &layout.indicators {
        let grid = OutputGrid::of(state, row.output);
        let tone = if row.live {
            recording_rgba()
        } else {
            shell_rgba(|palette| palette.status.warning)
        };
        skin::dialog(
            &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
            &theme,
            area(row.rectangle),
            &plate_look(portal_indicator_rgba(), tone, Rounding::Medium, Lift::Popup),
        );
        push_solid(
            scene.solids,
            Rect {
                x: row.rectangle.x + 6,
                y: row.rectangle.y + (row.rectangle.height - 8) / 2,
                width: 8,
                height: 8,
            },
            tone,
            false,
        );
        let text_limit = if row.details.width == 0 {
            (row.rectangle.width - 22).max(1)
        } else {
            (row.details.x - row.rectangle.x - 18).max(1)
        };
        let label = fitted_text(detail_font(), &row.label, text_limit);
        push_label(
            scene,
            grid,
            detail_font(),
            &label,
            row.rectangle.x + 18,
            row.rectangle.y + (row.rectangle.height - detail_font().line_height) / 2,
            text_rgba(),
        );
        if row.details.width > 0 {
            let word = if open_on == Some(row.output) {
                "Hide"
            } else {
                "Details"
            };
            push_camera_button(scene, state, grid, row.details, word, true);
        }
    }
    for plate in &layout.microphone {
        push_microphone_plate(scene, state, plate);
    }

    let Some(panel) = layout.panel.as_ref() else {
        return;
    };
    let grid = OutputGrid::of(state, panel.output);
    skin::dialog(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &theme,
        area(panel.panel),
        &panel_look(),
    );
    let inner = (panel.panel.width - 2 * CAMERA_PANEL_PADDING).max(1);
    push_label(
        scene,
        grid,
        heading_font(),
        &fitted_text(heading_font(), &panel.title, inner),
        panel.text_x,
        panel.panel.y + CAMERA_PANEL_PADDING,
        text_rgba(),
    );
    for (lines, y, rgba) in [
        (&panel.coverage, panel.coverage_y, text_rgba()),
        (&panel.device_note, panel.device_note_y, text_rgba()),
        (&panel.caveat, panel.caveat_y, start_detail_rgba()),
    ] {
        for (index, line) in lines.iter().enumerate() {
            push_label(
                scene,
                grid,
                detail_font(),
                line,
                panel.text_x,
                y + i32::try_from(index).unwrap_or(0) * detail_font().line_height,
                rgba,
            );
        }
    }
    for row in &panel.rows {
        push_label(
            scene,
            grid,
            body_font(),
            &fitted_text(body_font(), &row.title, row.rectangle.width),
            row.rectangle.x,
            row.rectangle.y,
            text_rgba(),
        );
        push_label(
            scene,
            grid,
            detail_font(),
            &fitted_text(detail_font(), &row.detail, row.rectangle.width),
            row.rectangle.x,
            row.rectangle.y + body_font().line_height,
            start_detail_rgba(),
        );
    }
    if let Some((said, y)) = panel.empty.as_ref() {
        push_label(
            scene,
            grid,
            detail_font(),
            &fitted_text(detail_font(), said, inner),
            panel.text_x,
            *y,
            start_detail_rgba(),
        );
    }
    if let (Some((said, y)), Some(previous), Some(next)) =
        (panel.page.as_ref(), panel.previous, panel.next)
    {
        push_label(
            scene,
            grid,
            detail_font(),
            &fitted_text(detail_font(), said, (previous.x - panel.text_x - 4).max(1)),
            panel.text_x,
            *y,
            start_detail_rgba(),
        );
        push_camera_button(scene, state, grid, previous, "Previous", panel.first > 0);
        push_camera_button(
            scene,
            state,
            grid,
            next,
            "Next",
            panel.first + panel.page_size < panel.total,
        );
    }
    push_camera_button(
        scene,
        state,
        grid,
        panel.check_again,
        "Check again",
        panel.can_retry,
    );
    push_camera_button(scene, state, grid, panel.close, "Close", true);
}
