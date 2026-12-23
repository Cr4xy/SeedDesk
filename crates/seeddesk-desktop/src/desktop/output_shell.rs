use super::*;

/// An output too small for a usable bar and work area keeps its full surface.
pub(super) fn fits_bar(output: Rect) -> bool {
    output.height >= bar_height() * 2 && output.width >= menu_button_width()
}

/// Logical output geometry and bar presence. Outputs too small for a bar and outputs with a hidden
/// bar behave identically, so bar-dependent queries take `ShellOutput` rather than a bare `Rect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShellOutput {
    pub(super) rectangle: Rect,
    pub(super) bar: bool,
    pub(super) edge: BarEdge,
    /// How many icons of their own programs are asking to draw on this bar's
    /// tray. Every offered icon stands on one bar — a client has one surface,
    /// so it can be in one place — and this is the output carrying them.
    pub(super) tray_inlays: usize,
    /// Tray icons published over session buses (app-drawn surfaces or shell-drawn pictures), placed
    /// on the same bar after `tray_inlays`.
    pub(super) tray_items: usize,
    /// Whether this bar reserves fixed room for the recording readout (active or recently ended),
    /// preventing the tray and FPS readout from shifting as digit counts change.
    pub(super) recording: bool,
    /// System-status buttons reserved on this bar, determined globally from machine hardware so
    /// every bar reserves identical space and elements to the left stay aligned.
    pub(super) status: StatusPresence,
    /// Whether a fullscreen window hides this bar. Kept separate from `bar` so fullscreen apps do
    /// not resize background maximized windows or drop window-list buttons, and the bar reappears
    /// immediately when uncovered.
    pub(super) covered: bool,
    pub(super) desktops: usize,
    /// Space third-party panels reserve along this display's edges, which
    /// windows keep clear of. See [`layer_layout`].
    pub(super) reserved: ReservedEdges,
}

impl ShellOutput {
    /// Geometry-only fallback for broker shortcut placement without desktop state (assumes a bottom
    /// bar when space fits). Uses fixed status presence rather than querying live services (e.g.
    /// battery) so geometry stays service-independent.
    pub(super) fn sized(rectangle: Rect) -> Self {
        Self::sized_on(rectangle, BarEdge::default())
    }

    pub(super) fn sized_on(rectangle: Rect, edge: BarEdge) -> Self {
        Self {
            rectangle,
            bar: fits_bar(rectangle),
            edge: edge.fitted(rectangle),
            tray_inlays: 0,
            tray_items: 0,
            recording: false,
            status: StatusPresence::default(),
            covered: false,
            desktops: ORIGINAL_DESKTOP_COUNT,
            reserved: ReservedEdges::default(),
        }
    }

    /// Whether this output displays a visible, interactive bar (`bar && !covered`). Layout space
    /// reservation and window-list queries must check `bar` instead.
    pub(super) const fn shows_bar(self) -> bool {
        self.bar && !self.covered
    }
}

/// Whether the frontmost window touching this screen is fullscreen. Only the topmost touching
/// window governs coverage so raising another window above a fullscreen one reveals the bar.
pub(super) fn output_is_covered(state: &DesktopState, output: Rect) -> bool {
    state
        .windows
        .iter()
        .filter(|window| window.mapped && window.presentation.shown)
        .rfind(|window| covered_area(window.rectangle, output) > 0)
        .is_some_and(|window| {
            window.presentation.fullscreen && rectangle_fits(output, window.rectangle)
        })
}

pub(super) fn sized_outputs(state: &DesktopState) -> Vec<ShellOutput> {
    let edges = bar_edges(state);
    state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .map(|(index, rectangle)| {
            ShellOutput::sized_on(rectangle, display_bar_edge(state, &edges, index))
        })
        .collect()
}

fn display_bar_edge(
    state: &DesktopState,
    edges: &BTreeMap<String, BarEdge>,
    index: usize,
) -> BarEdge {
    state
        .displays
        .get(index)
        .and_then(|display| edges.get(&display.name).copied())
        .unwrap_or_default()
}

/// Builds `ShellOutput`s for all displays; the primary display always keeps its bar regardless of
/// hidden-bar settings so the desktop is never left barless.
pub(super) fn shell_outputs(state: &DesktopState) -> Vec<ShellOutput> {
    let hidden = if matches!(state.display_change, DisplayChange::Pending { .. }) {
        generation_state(state)
            .display_trial_bars
            .clone()
            .unwrap_or_else(|| persistent_state(state).hidden_bars.clone())
    } else {
        persistent_state(state).hidden_bars.clone()
    };
    // Shows the recording indicator on every bar because recording is desktop-wide, not scoped to a
    // single display.
    let generation = generation_state(state);
    let edges = bar_edges(state);
    let reports_recording = generation.recording.is_some()
        || generation.recording_notice.is_some()
        || !generation.recording_save.is_empty();
    let mut outputs = state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .map(|(index, rectangle)| ShellOutput {
            rectangle,
            bar: state
                .displays
                .get(index)
                .is_none_or(|display| display.mirror_of.is_none())
                && fits_bar(rectangle)
                && state
                    .displays
                    .get(index)
                    .is_none_or(|display| display.primary || !hidden.contains(&display.name)),
            edge: display_bar_edge(state, &edges, index).fitted(rectangle),
            tray_inlays: 0,
            tray_items: 0,
            recording: reports_recording,
            status: status_presence(),
            covered: output_is_covered(state, rectangle),
            desktops: desktop_count(state),
            reserved: ReservedEdges::default(),
        })
        .collect::<Vec<_>>();
    let (_, reserved) = layer_layout(state, &outputs);
    for (output, reserved) in outputs.iter_mut().zip(reserved) {
        output.reserved = reserved;
    }
    // Places all tray inlays and published items on the first `shows_bar()` output: each client has
    // one surface, and placing inlays on a fullscreen-covered bar would draw them over the
    // fullscreen window.
    if let Some(first) = outputs.iter().position(|output| output.shows_bar()) {
        outputs[first].tray_inlays = offered_tray_icons(state);
        outputs[first].tray_items = published_tray_icons(state);
    }
    outputs
}

/// Target bar for keyboard shortcuts: the bar on the pointer's output, falling back to the first
/// bar-carrying output (since every bar shares the same Menu button and strip), or `None` if no bar
/// is shown.
pub(super) fn pointed_bar_output(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    let outputs = shell_outputs(state);
    outputs
        .iter()
        .position(|output| output.shows_bar() && output.rectangle.contains(state.pointer))
        .or_else(|| outputs.iter().position(|output| output.shows_bar()))
        .map(|index| (index, outputs[index]))
}

/// Visible bar under the pointer; excludes fullscreen-covered bars so retained bar geometry cannot
/// intercept pointer hits through a fullscreen window.
pub(super) fn bar_at_pointer(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    shell_outputs(state)
        .into_iter()
        .enumerate()
        .find(|(_, output)| output.shows_bar() && bar_rect(*output).contains(state.pointer))
}

pub(super) fn offered_tray_icons(state: &DesktopState) -> usize {
    if tray_is_covered(state) {
        return 0;
    }
    state
        .inlays
        .iter()
        .filter(|inlay| inlay.role == TRAY_ICON_ROLE)
        .count()
}

/// Count of bus-published tray icons, suppressed whenever `tray_is_covered` hides drawn inlays so
/// all tray items behave uniformly.
pub(super) fn published_tray_icons(state: &DesktopState) -> usize {
    if tray_is_covered(state) {
        return 0;
    }
    tray_items().len()
}

/// Whether lock/auth curtains or snipping cover the tray; inlays render above the shell and must be
/// hidden then, whereas shell popups (menu, calendar, settings) do not reach the strip.
pub(super) fn tray_is_covered(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some()
}

/// Usable window area of an output, clearing its bar (even while fullscreen-covered, so fullscreen
/// apps do not resize background maximized windows) and third-party reserved edges.
pub(super) fn work_area(output: ShellOutput) -> Rect {
    let area = if output.bar {
        clear_of_bar(output)
    } else {
        output.rectangle
    };
    if output.reserved == ReservedEdges::default() {
        area
    } else {
        output.reserved.shrink(area)
    }
}

pub(super) fn bar_rect(output: ShellOutput) -> Rect {
    output
        .edge
        .strip(output.rectangle, bar_thickness(output.edge))
}

/// The Menu button, filling the corner the bar starts in, or the one it ends in
/// for a theme that puts the launcher last ([`bar_section_shifts`]). In a column
/// it is a square carrying its mark alone.
pub(super) fn menu_button_rect(output: ShellOutput) -> Rect {
    moved_along(
        output.edge,
        launcher_menu_button(output),
        bar_section_shift(output, BarSection::Launcher),
    )
}

/// The Menu button where Original's order of the bar puts it, at its start.
pub(super) fn launcher_menu_button(output: ShellOutput) -> Rect {
    let bar = bar_rect(output);
    let length = if output.edge.is_side() {
        bar.width
    } else {
        menu_button_width()
    };
    output.edge.span(
        bar,
        output.edge.start(bar),
        length.min(output.edge.length(bar)),
    )
}

/// The box the Menu button's sprout occupies: left-padded inside the button
/// and centered on the bar, with the button's label following it. A column's
/// button has no label, and its sprout stands in the middle.
pub(super) fn seed_icon_rect(output: ShellOutput) -> Rect {
    let button = menu_button_rect(output);
    let x = if output.edge.is_side() {
        button.x + (button.width - seed_icon_width()) / 2
    } else {
        button.x + 12
    };
    Rect {
        x,
        y: button.y + (button.height - seed_icon_height()) / 2,
        width: seed_icon_width(),
        height: seed_icon_height(),
    }
}

/// Logical-pixel lift of the Menu button's sprout: scales the rise-and-bob curve by an open/close
/// envelope while keeping the bob running during release so it settles smoothly.
pub(super) fn float_lift(float: SproutFloat) -> f32 {
    let Some(motion) = menu_button_float() else {
        return 0.0;
    };
    let seconds = |micros: u64| micros as f32 / 1_000_000.0;
    // Original eases it out, so the mark leaves the bar briskly and arrives
    // gently, and settles it back along a smoothstep.
    let opened = motion.rise.eased(float.micros);
    let closed = float
        .released_micros
        .map_or(1.0, |released| 1.0 - motion.fall.eased(released));
    let breath = (seconds(float.micros) / seconds(u64::from(motion.breath_ms) * 1_000)
        * std::f32::consts::TAU)
        .sin()
        .mul_add(motion.bob, motion.lift);
    breath * opened * closed
}

/// How the Menu button's mark floats: the theme's `motion.menu_button`, or
/// not at all under reduced motion or a theme that leaves it out.
pub(super) fn menu_button_float() -> Option<seeddesk_ui::appearance::theme::motion::Float> {
    seeddesk_ui::appearance::motion::running(|motion| motion.menu_button)
}

/// Advances Menu button float state against pointer position on every composition round-trip,
/// clearing wake-up requests on the exact answer where the float settles.
pub(super) fn settle_float(state: &mut DesktopState) {
    let generation = generation_state(state);
    let outputs = shell_outputs(state);
    let standing = |index: usize| {
        !generation.locked() && outputs.get(index).is_some_and(|output| output.shows_bar())
    };
    let floats = menu_button_float();
    let hovered = outputs
        .iter()
        .position(|output| output.shows_bar() && menu_button_rect(*output).contains(state.pointer));
    let hovered = hovered.filter(|_| floats.is_some());
    let hovered = hovered.filter(|index| standing(*index));
    let float = generation.float;
    let next = match (float, hovered) {
        (None, None) => None,
        // The mark rises from exactly where it rests, so beginning a float
        // changes nothing about the frame that begins it.
        (None, Some(output)) => Some(SproutFloat {
            output,
            micros: 0,
            released_micros: None,
        }),
        (Some(float), Some(output)) if float.output == output => Some(SproutFloat {
            released_micros: None,
            ..float
        }),
        // Crossing from one screen's Menu button to another's: the pointer
        // spent the whole trip between them off both, so the float it left
        // behind has already settled and this one starts.
        (Some(_), Some(output)) => Some(SproutFloat {
            output,
            micros: 0,
            released_micros: None,
        }),
        // A float whose button has gone — a display unplugged, a bar hidden,
        // the curtain drawn over it — has nothing left to settle onto, so it
        // ends outright instead of easing down behind something.
        (Some(float), None) if !standing(float.output) => None,
        (Some(float), None) => match float.released_micros {
            Some(released)
                if floats.is_none_or(|floats| released >= floats.fall.duration_micros()) =>
            {
                None
            }
            Some(_) => Some(float),
            None => Some(SproutFloat {
                released_micros: Some(0),
                ..float
            }),
        },
    };
    if next != float {
        update_generation_state(state, |generation| generation.float = next);
    }
    if next.is_some() {
        request_wake(state, FLOAT_FRAME_MICROS);
    }
}

static DOORBELL: std::sync::OnceLock<Option<std::os::fd::OwnedFd>> = std::sync::OnceLock::new();

/// Adopts the broker's doorbell before any thread can fork. A generation
/// started without one asks for wake-ups on a timer wherever it would ring.
pub(super) fn adopt_doorbell() {
    DOORBELL.get_or_init(|| {
        let fd: std::os::fd::RawFd =
            std::env::var(seeddesk_core::desktop_protocol::DESKTOP_DOORBELL_FD_ENV)
                .ok()?
                .parse()
                .ok()?;
        (fd > 2).then(|| {
            // SAFETY: the broker inherited this dedicated descriptor exactly
            // once; adoption gives it its sole owner in this generation.
            unsafe { std::os::fd::FromRawFd::from_raw_fd(fd) }
        })
    });
}

pub(super) fn doorbell_available() -> bool {
    DOORBELL.get().is_some_and(Option::is_some)
}

/// Asks the broker for a wake-up event, from any thread: what one of the
/// generation's own threads finished is then taken in at once, without the
/// generation having asked to be woken on a timer to look for it.
pub(crate) fn ring_doorbell() {
    if let Some(Some(doorbell)) = DOORBELL.get() {
        let _ = rustix::io::write(doorbell, &1_u64.to_ne_bytes());
    }
}

/// Folds a wake-up into the state's single broker timer (soonest wins across concurrent
/// animations). Clamps to the broker's floor because requesting below it (e.g. an unrounded
/// 22-microsecond locale-bar remainder) fails the generation outright until Super+W.
pub(super) fn request_wake(state: &mut DesktopState, micros: u64) {
    state.request_wake_micros(micros);
}

pub(super) fn advance_float(state: &mut DesktopState, elapsed_micros: u64) {
    let step = elapsed_micros.min(FLOAT_MAX_STEP_MICROS);
    update_generation_state(state, |generation| {
        if let Some(float) = generation.float.as_mut() {
            float.micros = float.micros.saturating_add(step);
            if let Some(released) = float.released_micros.as_mut() {
                *released = released.saturating_add(step);
            }
        }
    });
}
