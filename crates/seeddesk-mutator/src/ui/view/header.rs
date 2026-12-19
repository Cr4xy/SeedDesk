use super::*;
use crate::{themed, themed_metric, themed_text};
use seeddesk_ui::appearance::skin::Icon;

/// Fixed control slots keep neighbors from shifting when controls appear or disappear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeaderLayout {
    pub(crate) controls: [Area; 8],
    pub(crate) bottom: i32,
    pub(crate) controls_space: i32,
    pub(crate) information_top: Option<i32>,
    /// Present when controls exceed two rows; collapses them into an overlay panel over the
    /// conversation so the conversation keeps its vertical space.
    pub(crate) collapsed: Option<CollapsedHeader>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CollapsedHeader {
    pub(crate) toggle: Area,
    /// The panel the controls stand in while it is open, below the toggle
    /// and over the top of the conversation. Every slot lies inside it.
    pub(crate) panel: Area,
}

/// Max control rows kept inline before folding behind toggle; the default window already needs 2,
/// where manual use and VM acceptance expect them.
const HEADER_MOST_CONTROL_ROWS: usize = 2;

const HEADER_TOGGLE_WIDTH: i32 = 48;

const HEADER_PANEL_PADDING: i32 = 10;

struct ControlFlow {
    controls: [Area; 8],
    rows: usize,
    first_left: i32,
    last_top: i32,
}

/// Keep scroll-revealed controls below the permanent title-bar buttons at
/// every text size; their fixed squares do not shrink with the text.
pub(crate) fn upper_viewport_top() -> i32 {
    seeddesk_ui::appearance::metric(32)
        .max(WINDOW_CONTROL_TOP + WINDOW_CONTROL_SIZE + seeddesk_ui::appearance::metric(8))
}

/// Project an upper-panel anchor exactly as its drawn and hit-tested control.
pub(crate) fn upper_screen_area(
    area: Area,
    content: Option<ContentViewport>,
    question: Option<crate::QuestionViewport>,
) -> Area {
    if let Some(layout) = content {
        Area {
            y: area.y + layout.origin,
            ..area
        }
    } else {
        question
            .filter(|layout| layout.extra > 0)
            .map_or(area, |layout| layout.screen(area))
    }
}

/// The entire page shares this viewport only when its pinned header leaves
/// less than the page's measured minimum. Its gutter was reserved
/// in the header and every page's content column before the overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContentViewport {
    pub(crate) viewport: Area,
    pub(crate) origin: i32,
    pub(crate) page_height: i32,
    pub(crate) scrollbar: Scrollbar,
}

impl ContentViewport {
    pub(crate) fn new(
        sidebar: i32,
        width: i32,
        height: i32,
        top: i32,
        scroll: i32,
    ) -> Option<Self> {
        let metric = seeddesk_ui::appearance::metric;
        let minimum_control = metric(34).max(40) + metric(16) * 2;
        Self::with_minimum(sidebar, width, height, top, scroll, minimum_control)
    }

    pub(crate) fn with_minimum(
        sidebar: i32,
        width: i32,
        height: i32,
        top: i32,
        scroll: i32,
        minimum: i32,
    ) -> Option<Self> {
        let metric = seeddesk_ui::appearance::metric;
        if height - top >= minimum {
            return None;
        }
        let page_height = height.max(top.saturating_add(metric(240).max(minimum)));
        let viewport = Area {
            x: sidebar,
            y: upper_viewport_top(),
            width: (width - sidebar - 20).max(1),
            height: (height - upper_viewport_top()).max(1),
        };
        let extra = page_height
            .saturating_sub(height)
            .saturating_add(viewport.y);
        let offset = scroll.clamp(0, extra);
        Some(Self {
            viewport,
            origin: viewport.y - offset,
            page_height,
            scrollbar: Scrollbar {
                x: width - scrollbar_width() - 8,
                track_top: viewport.y,
                track_height: viewport.height,
                total: i64::from(viewport.height + extra),
                visible: i64::from(viewport.height),
                offset: i64::from(offset),
            },
        })
    }
    pub(crate) fn whole(self, area: Area) -> bool {
        area.x >= self.viewport.x
            && area.x + area.width <= self.viewport.x + self.viewport.width
            && area.y >= self.viewport.y
            && area.y + area.height <= self.viewport.y + self.viewport.height
    }
}

impl HeaderLayout {
    pub(crate) fn new(sidebar: i32, width: u32) -> Self {
        use seeddesk_ui::appearance::metric;
        #[cfg(test)]
        HEADER_LAYOUTS.with(|count| count.set(count.get() + 1));
        let sizes = HeaderSizes::read();
        let right = i32::try_from(width).unwrap_or(i32::MAX) - HEADER_ACTION_RIGHT;
        let left = sidebar + metric(8);
        let flow = Self::flow(&sizes, left, right, sizes.action_top);
        let folded = (flow.rows > HEADER_MOST_CONTROL_ROWS)
            .then(|| Self::fold(&sizes, left, right))
            // The panel stands whole in the smallest window the Mutator is
            // given; where it could not, as at the largest text sizes, the
            // header keeps its controls and scrolls with the page as before.
            .filter(|(_, collapsed)| {
                collapsed.panel.y + collapsed.panel.height
                    <= i32::try_from(crate::MINIMUM_WINDOW.1).unwrap_or(i32::MAX)
            });
        let (controls, first_left, y, collapsed) = match folded {
            None => (flow.controls, flow.first_left, flow.last_top, None),
            Some((controls, collapsed)) => (
                controls,
                collapsed.toggle.x,
                sizes.action_top,
                Some(collapsed),
            ),
        };
        let controls_space =
            i32::try_from(width).unwrap_or(i32::MAX) - first_left + HEADER_CONTROL_GAP;
        let path_room = i32::try_from(width).unwrap_or(i32::MAX) - sidebar - 28 - controls_space;
        let information_top =
            (path_room < metric(240)).then_some(y + sizes.action_height + metric(8));
        Self {
            controls,
            bottom: information_top.map_or_else(
                || (y + sizes.action_height + metric(14)).max(sizes.height),
                |top| top + metric(50),
            ),
            controls_space,
            information_top,
            collapsed,
        }
    }

    fn fold(sizes: &HeaderSizes, left: i32, right: i32) -> ([Area; 8], CollapsedHeader) {
        use seeddesk_ui::appearance::metric;
        let toggle_width = metric(HEADER_TOGGLE_WIDTH).min((right - left).max(1));
        let toggle = Area {
            x: right - toggle_width,
            y: sizes.action_top,
            width: toggle_width,
            height: sizes.action_height,
        };
        let padding = metric(HEADER_PANEL_PADDING);
        let panel_top = toggle.y + toggle.height + metric(6);
        let inside = Self::flow(sizes, left + padding, right - padding, panel_top + padding);
        let panel_left = (inside.first_left - padding).max(left - metric(8));
        let panel = Area {
            x: panel_left,
            y: panel_top,
            width: right - panel_left,
            height: inside.last_top + sizes.action_height + padding - panel_top,
        };
        (inside.controls, CollapsedHeader { toggle, panel })
    }

    fn flow(sizes: &HeaderSizes, left: i32, right: i32, top: i32) -> ControlFlow {
        use seeddesk_ui::appearance::metric;
        let room = (right - left).max(1);
        let mut x = right;
        let mut y = top;
        let mut rows = 1;
        let mut first_left = right;
        let mut controls = [Area {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }; 8];
        // Point at is always present and anchors the row at the right edge.
        // The candidate's reserved slot comes after the working controls,
        // so an absent offer never leaves empty space outside the row.
        for index in [
            Self::POINT,
            Self::STOP,
            Self::TAKEOVER,
            Self::CHANGES,
            Self::VM,
            Self::WATCH_VM,
            Self::SETTINGS,
            Self::ACTION,
        ] {
            let width = sizes.widths[index].min(room);
            if x - width < left {
                x = right;
                y += sizes.action_height + metric(8);
                rows += 1;
            }
            if index == Self::ACTION && y > top {
                // An offer's advisory sits above it, clear of the previous
                // row even when the offer is the last slot to wrap.
                y += (sizes.advisory_height + HEADER_CANDIDATE_ADVISORY_GAP - metric(8)).max(0);
            }
            x -= width;
            controls[index] = Area {
                x,
                y,
                width,
                height: sizes.action_height,
            };
            first_left = first_left.min(x);
            x -= HEADER_CONTROL_GAP;
        }
        ControlFlow {
            controls,
            rows,
            first_left,
            last_top: y,
        }
    }

    pub(crate) fn controls_stand(&self, panel_open: bool) -> bool {
        self.collapsed.is_none() || panel_open
    }

    /// Take every control out of reach while a narrow header's panel is
    /// closed: each slot keeps no area, so nothing measured against it hits.
    pub(crate) fn fold_controls(&mut self) {
        if let Some(collapsed) = self.collapsed {
            self.controls.fill(Area {
                x: collapsed.toggle.x,
                y: collapsed.toggle.y,
                width: 0,
                height: 0,
            });
        }
    }

    pub(crate) fn slot_of(&self, target: ClickTarget) -> Option<Area> {
        Some(match target {
            ClickTarget::PointAtWidget => self.point(),
            ClickTarget::StopAgent => self.stop(),
            ClickTarget::TakeOver => self.takeover(),
            ClickTarget::OpenChangedFiles => self.changes(),
            ClickTarget::VmControl => self.vm(),
            ClickTarget::WatchVm => self.watch_vm(),
            ClickTarget::ChatSettings => self.settings(),
            ClickTarget::Candidate(_) | ClickTarget::BlockedTry => self.action(),
            ClickTarget::CandidateAdvisory => self.candidate_advisory(),
            _ => return None,
        })
    }

    const ACTION: usize = 0;
    const STOP: usize = 1;
    const POINT: usize = 2;
    const TAKEOVER: usize = 3;
    const CHANGES: usize = 4;
    const VM: usize = 5;
    const WATCH_VM: usize = 6;
    const SETTINGS: usize = 7;

    pub(crate) fn action(&self) -> Area {
        self.controls[Self::ACTION]
    }

    pub(crate) fn stop(&self) -> Area {
        self.controls[Self::STOP]
    }

    pub(crate) fn point(&self) -> Area {
        self.controls[Self::POINT]
    }

    pub(crate) fn takeover(&self) -> Area {
        self.controls[Self::TAKEOVER]
    }

    /// Placed inside Point at..., Stop, and candidate action so appearing or disappearing with an
    /// open chat never shifts them; only header text yields.
    pub(crate) fn changes(&self) -> Area {
        self.controls[Self::CHANGES]
    }

    /// Innermost header control; belongs to the open chat so appearing or disappearing never shifts
    /// controls outside it.
    pub(crate) fn vm(&self) -> Area {
        self.controls[Self::VM]
    }

    pub(crate) fn watch_vm(&self) -> Area {
        self.controls[Self::WATCH_VM]
    }

    /// Drops the open chat's settings card; outlined on a quiet fill so it does not read as an
    /// action button.
    pub(crate) fn settings(&self) -> Area {
        self.controls[Self::SETTINGS]
    }

    /// The persistent amber strip attached directly above an actionable
    /// candidate whose accepted app payloads crossed the soft size threshold.
    pub(crate) fn candidate_advisory(&self) -> Area {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        let action = self.action();
        let height = themed_metric(|spacing| spacing.header.candidate_advisory_height);
        Area {
            x: action.x,
            y: action.y - HEADER_CANDIDATE_ADVISORY_GAP - height,
            width: action.width,
            height,
        }
    }

    /// Stops before header controls just like the drawn path, preventing clicks on Try/Stop from
    /// hitting here and path clicks from dragging the title bar.
    pub(crate) fn worktree_path(&self, sidebar: i32, width: u32) -> Area {
        self.worktree_path_beside(sidebar, width, self.controls_space)
    }

    fn worktree_path_beside(&self, sidebar: i32, width: u32, controls_space: i32) -> Area {
        let width = i32::try_from(width).unwrap_or(i32::MAX);
        Area {
            x: sidebar + 28,
            y: self
                .information_top
                .map_or_else(header_worktree_path_hit_top, |top| {
                    top + seeddesk_ui::appearance::metric(24)
                }),
            width: if self.information_top.is_some() {
                width.saturating_sub(sidebar + 56).max(1)
            } else {
                width
                    .saturating_sub(sidebar + 28)
                    .saturating_sub(controls_space)
                    .max(0)
            },
            height: header_worktree_path_hit_height(),
        }
    }
}

#[cfg(test)]
thread_local! {
    static HEADER_LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn header_layouts_measured() -> usize {
    HEADER_LAYOUTS.with(std::cell::Cell::get)
}

struct HeaderSizes {
    widths: [i32; 8],
    height: i32,
    action_top: i32,
    action_height: i32,
    advisory_height: i32,
}

impl HeaderSizes {
    fn read() -> Self {
        use seeddesk_ui::appearance::{metric, text_pixels, theme};
        // All eight widths determine whether and where a grant appears.
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        let (spacing, button, restart) = theme::with(|theme| {
            let header = &theme.spacing.mutator.header;
            let text = &theme.typography.mutator.header;
            let mut widths = [0; 8];
            widths[HeaderLayout::ACTION] = header.action_width;
            widths[HeaderLayout::STOP] = header.stop_width;
            widths[HeaderLayout::POINT] = header.point_width;
            widths[HeaderLayout::TAKEOVER] = header.takeover_width;
            widths[HeaderLayout::CHANGES] = header.changes_width;
            widths[HeaderLayout::VM] = header.vm_width;
            widths[HeaderLayout::WATCH_VM] = header.watch_vm_width;
            widths[HeaderLayout::SETTINGS] = header.settings_width;
            (
                Self {
                    widths,
                    height: header.height,
                    action_top: header.action_top,
                    action_height: header.action_height,
                    advisory_height: header.candidate_advisory_height,
                },
                text.button,
                text.restart,
            )
        });
        Self {
            widths: crate::localization::control_widths(
                spacing.widths.map(metric),
                text_pixels(button),
                text_pixels(restart),
            ),
            height: metric(spacing.height),
            action_top: metric(spacing.action_top),
            action_height: metric(spacing.action_height),
            advisory_height: metric(spacing.advisory_height),
        }
    }
}

/// Where the line under the title of the Merge Manager and Settings pages
/// begins, and its baseline: below the controls when they leave it no room
/// beside them.
fn header_detail_origin(sidebar: i32, width: u32) -> (i32, i32) {
    let information = HeaderLayout::new(sidebar, width).information_top;
    (
        sidebar + 28,
        information.map_or(96, |top| top + mutator_theme().metric(16)),
    )
}

/// Bounds of the Merge Manager status line in the header (phase and remaining merges), sized to the
/// drawn text for screen-reader naming.
pub(crate) fn manager_header_detail_area(
    sidebar: i32,
    width: u32,
    font: &Font,
    text: &str,
) -> Area {
    let size = mutator_theme().text(mutator_theme().typography().header.detail);
    let (left, baseline) = header_detail_origin(sidebar, width);
    let room = i32::try_from(width)
        .unwrap_or(i32::MAX)
        .saturating_sub(left)
        .max(1);
    Area {
        x: left,
        y: baseline - size.ceil() as i32,
        width: (text_width(font, text, size).ceil() as i32).clamp(1, room),
        height: (size * 1.35).ceil() as i32,
    }
}

pub(crate) fn header_height(sidebar: i32, width: u32) -> i32 {
    HeaderLayout::new(sidebar, width).bottom
}
#[cfg(test)]
pub(crate) fn header_action_top() -> i32 {
    themed_metric(|spacing| spacing.header.action_top)
}
const HEADER_CANDIDATE_ADVISORY_GAP: i32 = 3;
const CANDIDATE_ADVISORY_HEADING: &str = "Large app files";
const BLOCKED_TRY_TOOLTIP_HEADING: &str = "Why Try is unavailable";
const BLOCKED_TRY_TOOLTIP_MAX_WIDTH: i32 = 520;
const BLOCKED_TRY_TOOLTIP_MARGIN: i32 = 12;
const BLOCKED_TRY_TOOLTIP_GAP: i32 = 8;
#[cfg(test)]
pub(crate) fn header_vm_width() -> i32 {
    HeaderSizes::read().widths[HeaderLayout::VM]
}
#[cfg(test)]
pub(crate) fn header_title_baseline() -> i32 {
    themed_metric(|spacing| spacing.header.title_baseline)
}
/// Vertical clearance retained between the window-control row and the
/// title/status row. Geometry tests use the former warning text's size as the
/// shared minimum even though the warning is now a button.
#[cfg(test)]
pub(crate) fn header_warning_text_size() -> f32 {
    themed_text(|typography| typography.header.warning_clearance)
}
pub(crate) fn header_worktree_path_size() -> f32 {
    themed_text(|typography| typography.header.worktree_path)
}
/// Vertical room around that baseline that answers a press as opening the
/// path, rather than as a title-bar drag through the same band.
pub(crate) fn header_worktree_path_hit_top() -> i32 {
    themed_metric(|spacing| spacing.header.worktree_path_hit_top)
}
pub(crate) fn header_worktree_path_hit_height() -> i32 {
    themed_metric(|spacing| spacing.header.worktree_path_hit_height)
}
/// Empty room after the fitted worktree path. The link's hit band may use it
/// as a forgiving click target, but neither pointer-to-character mapping nor
/// selection painting may pretend it is text.
pub(crate) const HEADER_WORKTREE_PATH_RIGHT_PADDING: i32 = 28;
/// How far below the window's top edge the controls sit. They stand entirely
/// above the header's first line of text, so the row that warns about a
/// pending restart runs beneath them rather than into them.
const WINDOW_CONTROL_TOP: i32 = 6;
pub(super) fn window_control_hover_color() -> Color {
    themed(|palette| palette.header.window_control_hover)
}
/// Pointer drag distance (px) before handing a held title-bar press to the desktop as a window
/// move; keeps short jitter from blocking double-click maximize.
pub(super) const TITLE_BAR_MOVE_THRESHOLD: f64 = 8.0;
pub(crate) const DOUBLE_CLICK_MILLIS: u32 = 400;
/// Must stay below TITLE_BAR_MOVE_THRESHOLD so pointer wobble does not start a window drag.
pub(crate) const DOUBLE_CLICK_DISTANCE: f64 = 5.0;

/// Reads the account label from the window's latest settings list so renames show immediately;
/// leads the workspace line ahead of VM status and clips from the end.
pub(crate) fn header_account_label(entry: &ChatEntry, settings: &SettingsPanel) -> Option<String> {
    let account = entry.shared.provider_account.as_ref()?;
    let provider = crate::AccountProvider::of(account.backend)?;
    crate::chat_account_label(
        provider,
        &account.account,
        &settings.accounts.get(provider).accounts,
    )
}

/// Keeps ownership liveness distinct from conversation history so a dormant chat with no prior
/// turns is not described as resuming a previous process.
fn header_workspace_state<'a>(
    workspace_status: Option<&'a str>,
    liveness: &SharedLiveness,
    workspace_present: bool,
    conversation_started: bool,
    first_message_pending: bool,
) -> &'a str {
    const DEFERRED: &str = "workspace will be created when this chat starts";
    workspace_status.unwrap_or(match liveness {
        SharedLiveness::PreparedChatPending { .. } => text("preparing this requested chat"),
        // What the saved chat will say too, so the header holds still when
        // the saved row replaces this one; the status says it is creating.
        SharedLiveness::NewChatPending | SharedLiveness::NewChatFailed { .. } => text(DEFERRED),
        _ if !workspace_present => text(DEFERRED),
        SharedLiveness::PublicationPending { .. } => text("finishing durable chat publication"),
        SharedLiveness::Unknown => text("shared chat"),
        SharedLiveness::Live { .. } => text("open in another window; sends go there"),
        SharedLiveness::Dormant if !conversation_started && first_message_pending => {
            text("new chat; its first message is starting it")
        }
        SharedLiveness::Dormant if !conversation_started => {
            text("new chat; write its first message to start it")
        }
        SharedLiveness::Dormant => text("recorded conversation; write to continue it"),
    })
}

/// Minimize and Maximize are requested via xdg-shell for the compositor to perform; Close is
/// handled locally just like a compositor close event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowControl {
    Minimize,
    Maximize,
    Close,
}

impl WindowControl {
    /// Left to right, which is also outermost last.
    pub(crate) const ALL: [WindowControl; 3] = [
        WindowControl::Minimize,
        WindowControl::Maximize,
        WindowControl::Close,
    ];

    fn slot(self) -> usize {
        match self {
            WindowControl::Minimize => 0,
            WindowControl::Maximize => 1,
            WindowControl::Close => 2,
        }
    }
}

pub(crate) const BUILD_PREVIEW_LABEL: &str = "Build preview";

pub(crate) const BUILD_PREVIEW_DETAIL: &str = "No VM job needed this version's runtime, so its gate did not build it. This press builds it first, which takes a few minutes in the Test Worker Pool; then Try this version previews it.";

/// The header control the open chat should show. A still-queued proposal
/// outranks the host's Try or Merge offer: that work is already with the
/// manager, and taking it back is what the person can still do.
pub(crate) fn displayed_candidate_action(
    host_action: Option<CandidateAction>,
    snapshot: Option<&ManagerSnapshot>,
    identity: &str,
) -> Option<CandidateAction> {
    if snapshot.is_some_and(|snapshot| chat_has_withdrawable_queued_proposal(snapshot, identity)) {
        Some(CandidateAction::CancelMerge)
    } else {
        host_action
    }
}

pub(crate) fn header_action_area(sidebar: i32, width: u32) -> Area {
    HeaderLayout::new(sidebar, width).action()
}

pub(crate) fn header_candidate_advisory_area(sidebar: i32, width: u32) -> Area {
    HeaderLayout::new(sidebar, width).candidate_advisory()
}

pub(crate) fn candidate_advisory_label(_detail: &str) -> &'static str {
    text("!  Size warning")
}

pub(crate) fn candidate_advisory_target(
    header: &HeaderLayout,
    position: (f64, f64),
    visible: bool,
) -> Option<ClickTarget> {
    let (x, y) = position;
    (visible && x.is_finite() && y.is_finite() && header.candidate_advisory().contains(x, y))
        .then_some(ClickTarget::CandidateAdvisory)
}

/// Blocked Try still claims a hit target so clicks do not fall through to title-bar drag.
pub(crate) fn candidate_control_target(
    header: &HeaderLayout,
    position: (f64, f64),
    action: Option<CandidateAction>,
    blocked_try: bool,
) -> Option<ClickTarget> {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() || !header.action().contains(x, y) {
        return None;
    }
    action
        .map(ClickTarget::Candidate)
        .or(blocked_try.then_some(ClickTarget::BlockedTry))
}

/// Packs Stop beside the fixed Point at control; candidate offers take an inner slot so Stop never
/// shifts when an offer appears.
pub(crate) fn header_stop_area(sidebar: i32, width: u32, _action_present: bool) -> Area {
    HeaderLayout::new(sidebar, width).stop()
}

pub(crate) fn header_worktree_path_area(sidebar: i32, width: u32, controls_space: i32) -> Area {
    HeaderLayout::new(sidebar, width).worktree_path_beside(sidebar, width, controls_space)
}

/// The part of the worktree-path hit band in which text can actually be
/// fitted. The remaining right padding keeps a click easy to land without
/// turning blank header space into selectable characters.
pub(crate) fn header_worktree_path_text_area(
    sidebar: i32,
    width: u32,
    controls_space: i32,
) -> Area {
    let mut area = header_worktree_path_area(sidebar, width, controls_space);
    area.width = area
        .width
        .saturating_sub(HEADER_WORKTREE_PATH_RIGHT_PADDING)
        .max(0);
    area
}

pub(crate) fn header_worktree_path_line(
    font: &Font,
    path: &str,
    sidebar: i32,
    width: u32,
    room: i32,
) -> FittedPathLine {
    if HeaderLayout::new(sidebar, width).information_top.is_some() {
        FittedPathLine::middle(font, path, room, header_worktree_path_size())
    } else {
        FittedPathLine::of(font, path, room, header_worktree_path_size())
    }
}

/// The draw provenance of the semantic worktree-path leaf, kept beside the
/// renderer that owns those glyphs.
pub(crate) fn header_worktree_path_draw_source() -> WidgetSource {
    widget_source!(Draw)
}

/// Where the always-present Point at… control anchors the header at its right
/// edge. Rendering, click routing, and source inspection share this helper.
pub(crate) fn header_point_area(
    sidebar: i32,
    width: u32,
    _action_present: bool,
    _stop_present: bool,
) -> Area {
    HeaderLayout::new(sidebar, width).point()
}

/// The compiler-derived definition site for the Point at... widget, kept
/// beside the one geometry helper used to paint and hit-test it.
pub(crate) fn header_point_source() -> WidgetSource {
    widget_source!(Definition)
}

pub(crate) fn header_changes_area(
    sidebar: i32,
    width: u32,
    _action_present: bool,
    _stop_present: bool,
) -> Area {
    HeaderLayout::new(sidebar, width).changes()
}

pub(crate) fn header_takeover_area(
    sidebar: i32,
    width: u32,
    _action_present: bool,
    _stop_present: bool,
) -> Area {
    HeaderLayout::new(sidebar, width).takeover()
}

/// Placed inside Changes so opening a chat and revealing VM never shifts Try, Stop, Point at..., or
/// Changes under the pointer.
pub(crate) fn header_vm_area(
    sidebar: i32,
    width: u32,
    _action_present: bool,
    _stop_present: bool,
    _changes_present: bool,
) -> Area {
    HeaderLayout::new(sidebar, width).vm()
}

/// Placed inside Take VM because Watch VM appears or disappears dynamically with guest boot state
/// and must never shift Take VM under the pointer.
pub(crate) fn header_watch_vm_area(
    sidebar: i32,
    width: u32,
    _action_present: bool,
    _stop_present: bool,
    _changes_present: bool,
) -> Area {
    HeaderLayout::new(sidebar, width).watch_vm()
}

/// How much of the header's right edge its controls occupy, which is where
/// the header's own text has to stop.
#[allow(clippy::too_many_arguments)]
pub(crate) fn header_controls_space(
    sidebar: i32,
    width: u32,
    _action_present: bool,
    _stop_present: bool,
    _changes_present: bool,
    _vm_present: bool,
    _watch_vm_present: bool,
    _settings_present: bool,
) -> i32 {
    HeaderLayout::new(sidebar, width).controls_space
}

/// The Settings control of the open chat. It belongs to the open chat and
/// stands outside every other control, so appearing with a chat and going
/// away with it moves none of them.
pub(crate) fn header_settings_area(
    sidebar: i32,
    width: u32,
    _action: bool,
    _stop: bool,
    _changes: bool,
    _vm: bool,
    _watch_vm: bool,
) -> Area {
    HeaderLayout::new(sidebar, width).settings()
}

/// Placed below the window-control row and left of the attention badge so misses never trigger a
/// whole-session restart.
pub(crate) fn header_restart_area(sidebar: i32, width: u32) -> Area {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let theme = mutator_theme();
    let spacing = &theme.spacing().header;
    let restart_width = crate::localization::control_width(8, theme.metric(spacing.restart_width));
    let preferred = attention_badge_area(width).x - HEADER_CONTROL_GAP - restart_width;
    // Clamps left at status_left so the title is never covered (status yields first), and sits
    // below title-bar buttons (restart_top) so misclicks never trigger a full restart.
    let leftmost = sidebar.saturating_add(theme.metric(spacing.status_left));
    let rightmost =
        window_control_area(width, WindowControl::Minimize).x - WINDOW_CONTROL_GAP - restart_width;
    Area {
        x: preferred.max(leftmost).min(rightmost),
        y: theme.metric(spacing.restart_top),
        width: restart_width,
        height: theme.metric(spacing.restart_height),
    }
}

/// Clips before the restart button when visible so status ellipsizes without overlapping; during a
/// Flake Gate it also acts as the click target to open the panel.
pub(crate) fn header_status_line_area(sidebar: i32, width: u32, restart_visible: bool) -> Area {
    let theme = mutator_theme();
    let spacing = &theme.spacing().header;
    let size = theme.text(theme.typography().header.status) as i32;
    Area {
        x: sidebar.saturating_add(theme.metric(spacing.status_left)),
        y: theme.metric(spacing.title_baseline) - size,
        width: header_status_room(sidebar, width, restart_visible),
        height: size + 6,
    }
}

pub(crate) fn header_status_room(sidebar: i32, width: u32, restart_visible: bool) -> i32 {
    let right = if restart_visible {
        header_restart_area(sidebar, width).x - HEADER_CONTROL_GAP
    } else {
        i32::try_from(width).unwrap_or(i32::MAX) - HEADER_ACTION_RIGHT
    };
    right
        .saturating_sub(sidebar.saturating_add(themed_metric(|s| s.header.status_left)))
        .max(0)
}

/// Disabled restart still claims a hit target so clicks do not fall through to title-bar drag.
pub(crate) fn restart_control_target(
    position: (f64, f64),
    sidebar: i32,
    width: u32,
    state: Option<RestartControlState>,
) -> Option<ClickTarget> {
    let state = state?;
    if !header_restart_area(sidebar, width).contains(position.0, position.1) {
        return None;
    }
    Some(if state.is_actionable() {
        ClickTarget::RestartSeedDesk
    } else {
        ClickTarget::BlockedRestart
    })
}

pub(crate) fn header_restart_source() -> WidgetSource {
    widget_source!(Definition)
}

/// Positions minimize, maximize, and close at top-right with close outermost, right-aligned to the
/// same margin column as the candidate action below.
pub(crate) fn window_control_area(width: u32, control: WindowControl) -> Area {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let slot = i32::try_from(WindowControl::ALL.len() - control.slot() - 1).unwrap_or(0);
    Area {
        x: width
            - HEADER_ACTION_RIGHT
            - WINDOW_CONTROL_SIZE
            - slot * (WINDOW_CONTROL_SIZE + WINDOW_CONTROL_GAP),
        y: WINDOW_CONTROL_TOP,
        width: WINDOW_CONTROL_SIZE,
        height: WINDOW_CONTROL_SIZE,
    }
}

pub(crate) fn attention_badge_area(width: u32) -> Area {
    let minimize = window_control_area(width, WindowControl::Minimize);
    Area {
        x: minimize
            .x
            .saturating_sub(20)
            .saturating_sub(WINDOW_CONTROL_SIZE),
        y: minimize.y,
        width: WINDOW_CONTROL_SIZE,
        height: WINDOW_CONTROL_SIZE,
    }
}

pub(crate) fn window_control_at(position: (f64, f64), width: u32) -> Option<WindowControl> {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    WindowControl::ALL
        .iter()
        .copied()
        .find(|control| window_control_area(width, *control).contains(x, y))
}

/// Requires proximity in time/position and matching PressKey (e.g., same chat even if the row
/// moved); uses wrapping u32 subtraction because the compositor millisecond clock wraps.
pub(crate) fn completes_double_click(
    previous: Option<&PointerPress>,
    time: u32,
    position: (f64, f64),
    place: &PressPlace,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    if &previous.place != place {
        return false;
    }
    if !position.0.is_finite() || !position.1.is_finite() {
        return false;
    }
    time.wrapping_sub(previous.time) <= DOUBLE_CLICK_MILLIS
        && (position.0 - previous.position.0).hypot(position.1 - previous.position.1)
            <= DOUBLE_CLICK_DISTANCE
}

pub(crate) fn title_bar_press_travels(pressed: (f64, f64), position: (f64, f64)) -> bool {
    if !position.0.is_finite() || !position.1.is_finite() {
        return false;
    }
    (position.0 - pressed.0).hypot(position.1 - pressed.1) >= TITLE_BAR_MOVE_THRESHOLD
}

/// Title-bar drag/double-click band right of the sidebar; only claims presses that hit no live
/// header control.
pub(crate) fn header_drag_area(sidebar: i32, width: u32) -> Area {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    Area {
        x: sidebar,
        y: 0,
        width: width.saturating_sub(sidebar),
        height: header_height(sidebar, width as u32),
    }
}

/// The VM viewer is its own top-level window, so every unclaimed point of its
/// title band carries or double-clicks that window independently of Mutator.
pub(crate) fn vm_screen_header_drag_area(width: u32) -> Area {
    Area {
        x: 0,
        y: 0,
        width: i32::try_from(width).unwrap_or(i32::MAX),
        height: vm_screen_header_height(),
    }
}

/// Lay out detail raised beside the candidate action. It is anchored to the
/// control rather than the pointer, so the explanation stays still while the
/// pointer travels across the button or warning strip.
fn candidate_detail_card_layout(
    anchor: Area,
    font: &Font,
    width: u32,
    height: u32,
    detail: &str,
) -> (Area, Vec<String>) {
    hover_detail_card_layout(font, width, height, detail, anchor)
}

pub(crate) fn hover_detail_card_layout(
    font: &Font,
    width: u32,
    height: u32,
    detail: &str,
    anchor: Area,
) -> (Area, Vec<String>) {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let card_width = BLOCKED_TRY_TOOLTIP_MAX_WIDTH
        .min(width.saturating_sub(BLOCKED_TRY_TOOLTIP_MARGIN * 2))
        .max(HOVER_CARD_PADDING * 2 + 2);
    let text_width = card_width.saturating_sub(HOVER_CARD_PADDING * 2).max(1);
    let mut lines = wrap_text(font, detail, text_width, hover_card_text_size());
    let maximum_lines = ((height
        .saturating_sub(BLOCKED_TRY_TOOLTIP_MARGIN * 2)
        .saturating_sub(HOVER_CARD_PADDING * 2 + hover_card_heading_height()))
        / hover_card_line_height())
    .max(1) as usize;
    if lines.len() > maximum_lines {
        lines.truncate(maximum_lines);
        if let Some(last) = lines.last_mut() {
            *last = fit_text_prefix(
                font,
                &format!("{last} …"),
                text_width,
                hover_card_text_size(),
            );
        }
    }
    let card_height = HOVER_CARD_PADDING * 2
        + hover_card_heading_height()
        + i32::try_from(lines.len()).unwrap_or(1).max(1) * hover_card_line_height();
    let card = Area {
        x: (anchor.x + anchor.width - card_width)
            .min(width - BLOCKED_TRY_TOOLTIP_MARGIN - card_width)
            .max(BLOCKED_TRY_TOOLTIP_MARGIN),
        y: (anchor.y + anchor.height + BLOCKED_TRY_TOOLTIP_GAP)
            .min(height - BLOCKED_TRY_TOOLTIP_MARGIN - card_height)
            .max(BLOCKED_TRY_TOOLTIP_MARGIN),
        width: card_width,
        height: card_height,
    };
    (card, lines)
}

pub(crate) fn restart_tooltip_layout(
    font: &Font,
    sidebar: i32,
    width: u32,
    height: u32,
    detail: &str,
) -> (Area, Vec<String>) {
    hover_detail_card_layout(
        font,
        width,
        height,
        detail,
        header_restart_area(sidebar, width),
    )
}

pub(crate) fn render_restart_tooltip(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    font: &Font,
    detail: &str,
    label: &str,
) {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let (card, lines) = restart_tooltip_layout(font, sidebar, width, height, detail);
    render_hover_card(canvas, font, card, label, &lines);
}

fn blocked_try_tooltip_layout(
    anchor: Area,
    font: &Font,
    width: u32,
    height: u32,
    reason: &str,
) -> (Area, Vec<String>) {
    candidate_detail_card_layout(anchor, font, width, height, reason)
}

pub(crate) fn render_blocked_try_tooltip(
    anchor: Area,
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    reason: &str,
) {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let (card, lines) = blocked_try_tooltip_layout(anchor, font, width, height, reason);
    render_hover_card(
        canvas,
        font,
        card,
        text(BLOCKED_TRY_TOOLTIP_HEADING),
        &lines,
    );
}

pub(crate) fn render_build_preview_tooltip(
    anchor: Area,
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
) {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let (card, lines) =
        candidate_detail_card_layout(anchor, font, width, height, text(BUILD_PREVIEW_DETAIL));
    render_hover_card(canvas, font, card, text(BUILD_PREVIEW_LABEL), &lines);
}

pub(crate) fn candidate_advisory_card_layout(
    anchor: Area,
    font: &Font,
    width: u32,
    height: u32,
    detail: &str,
) -> (Area, Vec<String>) {
    candidate_detail_card_layout(anchor, font, width, height, detail)
}

pub(crate) fn render_candidate_advisory_card(
    anchor: Area,
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    detail: &str,
) {
    let (card, lines) = candidate_advisory_card_layout(anchor, font, width, height, detail);
    render_hover_card(canvas, font, card, text(CANDIDATE_ADVISORY_HEADING), &lines);
}

/// Draw the Settings control: its name and the chevron saying it drops a
/// card. While a subagent limit change is still being applied to a chat it
/// acts on the name is amber, as the card's note is.
fn render_header_settings(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    area: Area,
    applying: bool,
    open: bool,
) {
    let palette = &theme.palette().header;
    skins::on(canvas).font(font).button(
        area,
        &looks::header::settings(open),
        State::REST.pressed(open),
    );
    let size = theme.text(theme.typography().header.button);
    let gap = theme.metric(6);
    let chevron = theme.metric(8);
    let name = fit_text_prefix(
        font,
        text("Settings"),
        (area.width - gap - chevron - 12).max(0),
        size,
    );
    let name_width = text_width(font, &name, size).ceil() as i32;
    let group = name_width + gap + chevron;
    let left = area.x + (area.width - group).max(0) / 2;
    let baseline = area.y + theme.metric(23);
    draw_text(
        canvas,
        font,
        left,
        baseline,
        &name,
        size,
        if applying {
            subagent_limit_pending_text_color()
        } else {
            theme.color(palette.settings_label)
        },
    );
    draw_chevron(
        canvas,
        left + name_width + gap,
        area.y + area.height / 2,
        true,
        theme.color(palette.settings_chevron),
        area.y,
        area.y + area.height,
    );
}

/// Fit a translated caption inside its control when a squeezed content
/// column gives that permanent slot less room than the measured label needs.
#[allow(clippy::too_many_arguments)]
fn draw_header_control_label(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    baseline: i32,
    label: &str,
    size: f32,
    color: Color,
) {
    let label = fit_text_prefix(font, label, (area.width - 12).max(0), size);
    draw_centered_text(
        canvas,
        font,
        area.x + area.width / 2,
        baseline,
        &label,
        size,
        color,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_header_button(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    look: &Look,
    state: State,
    baseline: i32,
    label: &str,
    size: f32,
    color: Color,
) {
    skins::on(canvas).font(font).button(area, look, state);
    draw_header_control_label(canvas, font, area, baseline, label, size, color);
}

pub(crate) fn render_header(canvas: &mut Canvas<'_>, width: i32, font: &Font, view: &MutatorView) {
    let theme = mutator_theme();
    let palette = &theme.palette().header;
    let typography = &theme.typography().header;
    let spacing = &theme.spacing().header;
    let title_baseline = theme.metric(spacing.title_baseline);
    let status_quiet = theme.color(palette.status_quiet);
    let content_left = view.sidebar_width;
    let content_width = width.saturating_sub(content_left);
    let layout = HeaderLayout::new(view.sidebar_width, width as u32);
    let information = layout.information_top;
    skins::on(canvas).font(font).title_bar(
        Area {
            x: content_left,
            y: 0,
            width: content_width,
            height: layout.bottom,
        },
        &looks::header::strip(),
        &[],
    );
    draw_text(
        canvas,
        font.heading(),
        content_left + 28,
        title_baseline,
        "Mutator",
        theme.text(typography.title),
        theme.color(palette.title),
    );
    // Shows pending restart/filesystem build progress in the status slot so window-initiated waits
    // remain visible like a chat gate.
    let (status, color) = if let Some(pending) = view.filesystem_pending {
        (
            pending.to_owned(),
            theme.color(theme.palette().status.running),
        )
    } else if let Some(progress) = view.restart_progress {
        (
            progress.to_owned(),
            theme.color(theme.palette().status.running),
        )
    } else if view.manager_open {
        (
            view.merge_manager.phase_line(view.now_unix_ms),
            theme.color(if view.merge_manager.online {
                palette.manager_online
            } else {
                palette.manager_offline
            }),
        )
    } else if view.settings_open {
        (text("Settings").to_owned(), status_quiet)
    } else if view.chat_search.is_some() {
        (text("Search all chats").to_owned(), status_quiet)
    } else if view.flake_hunt.is_some() {
        (text("Flake hunt").to_owned(), status_quiet)
    } else if view.release_gate_open {
        (text("Release Gate").to_owned(), status_quiet)
    } else if view.wishlist.is_some() {
        (text("Harness wishlist").to_owned(), status_quiet)
    } else if view.test_jobs.is_some() {
        (text("Test Jobs").to_owned(), status_quiet)
    } else if let Some(multi) = &view.multi {
        // Multi-chat selection treats all selected chats equally, showing the selection count and
        // only batch controls (Stop, VM, Settings).
        (
            selected_chats_header_text(multi.panes.len()),
            theme.color(palette.selected_chats),
        )
    } else {
        match view.active_chat.map(|index| &view.chats[index]) {
            Some(entry) => entry.status_line(view.now_unix_ms),
            None => (text("No chat open").to_owned(), status_quiet),
        }
    };
    draw_fitted_text(
        canvas,
        font,
        content_left + theme.metric(spacing.status_left),
        title_baseline,
        &status,
        header_status_room(
            view.sidebar_width,
            u32::try_from(width).unwrap_or(u32::MAX),
            view.restart_control.is_some(),
        ),
        theme.text(typography.status),
        color,
    );
    let controlled = (!view.manager_open && !view.settings_open)
        .then(|| view.active_chat.map(|index| &view.chats[index]))
        .flatten();
    let controls_space = layout.controls_space;
    if let Some(state) = view.restart_control {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        let theme = mutator_theme();
        let palette = &theme.palette().header;
        let typography = &theme.typography().header;
        let area =
            header_restart_area(view.sidebar_width, u32::try_from(width).unwrap_or(u32::MAX));
        let (background, label_color) = if state.is_actionable() {
            (
                theme.color(palette.restart),
                theme.color(palette.restart_label),
            )
        } else {
            (
                theme.color(theme.palette().button.disabled),
                theme.color(theme.palette().button.on_disabled),
            )
        };
        draw_header_button(
            canvas,
            font,
            area,
            &looks::header::restart(background),
            State::REST.disabled(!state.is_actionable()),
            area.y + 20,
            state.label(),
            theme.text(typography.restart),
            label_color,
        );
    }
    match layout.collapsed {
        None => render_header_controls(canvas, width, font, view),
        Some(collapsed) => render_header_toggle(canvas, font, collapsed.toggle, view),
    }
    let info_room = content_width
        .saturating_sub(56)
        .saturating_sub(if information.is_some() {
            0
        } else {
            controls_space
        });
    if view.manager_open || view.settings_open {
        let manager_detail;
        let detail = if view.manager_open {
            let chat_title = |identity: &str| view.chat_title(identity);
            manager_detail = view
                .merge_manager
                .named_detail(&view.merge_manager.proposal_names(&chat_title));
            manager_detail.as_str()
        } else {
            text("Extra read-only directories for every chat sandbox (absolute or ~/…)")
        };
        let (left, baseline) = header_detail_origin(view.sidebar_width, width as u32);
        draw_fitted_text(
            canvas,
            font,
            left,
            baseline,
            detail,
            info_room.max(0),
            theme.text(typography.detail),
            theme.color(palette.detail),
        );
        return;
    }
    let Some(entry) = controlled else {
        return;
    };
    let shared = &entry.shared;
    let workspace_state = header_workspace_state(
        shared.workspace_status.as_deref(),
        &shared.liveness,
        shared.workspace_present,
        entry.chat.has_agent_input(),
        shared.pending_submission.is_some(),
    );
    // Neither a requested chat being prepared nor a new chat being saved has
    // a recorded base yet, and a workspace chat records one only when it
    // opens its worktree.
    let (workspace, workspace_color, path) = (
        if shared.liveness.is_provisional()
            || matches!(shared.liveness, SharedLiveness::PreparedChatPending { .. })
        {
            format!("{}  ·  {workspace_state}", shared.branch)
        } else if !shared.worktree_open {
            // A running host says so in its own status already.
            if shared.workspace_status.is_some() {
                format!("{}  ·  {workspace_state}", shared.branch)
            } else {
                format!(
                    "{}  ·  {}  ·  {workspace_state}",
                    shared.branch,
                    text("No worktree yet")
                )
            }
        } else {
            format!(
                "{}, {}  ·  {workspace_state}",
                crate::localization::CATALOG
                    .format(
                        seeddesk_locale::presentation::preferences().language,
                        "workspace.branch_base",
                        &[
                            ("branch", &shared.branch),
                            ("base_branch", &shared.base_branch),
                            ("oid", short_oid(&shared.base_oid))
                        ],
                        None
                    )
                    .unwrap_or_else(|_| format!(
                        "{}  ·  {}: {}@{}",
                        shared.branch,
                        text("workspace.base_heading"),
                        shared.base_branch,
                        short_oid(&shared.base_oid)
                    )),
                shared.base_advance.summary()
            )
        },
        theme.color(palette.workspace),
        entry.worktree_path().display().to_string(),
    );
    let workspace = workspace_line_with_vm(
        view.vm.as_ref().and_then(|vm| vm.status.as_deref()),
        &workspace,
    );
    let workspace = match header_account_label(entry, view.settings) {
        Some(account) => format!("{account}  ·  {workspace}"),
        None => workspace,
    };
    let workspace_size = theme.text(typography.workspace);
    let workspace_baseline = information.map_or(93, |top| top + theme.metric(16));
    match entry.quarantine() {
        // Quarantine chats have no branch, so they display their pill, lens, and pending count in
        // the branch slot.
        Some(identity) => render_header_quarantine(
            canvas,
            font,
            content_left + 28,
            workspace_baseline,
            info_room,
            identity,
            entry,
        ),
        None => draw_fitted_text(
            canvas,
            font,
            content_left + 28,
            workspace_baseline,
            &workspace,
            info_room,
            workspace_size,
            workspace_color,
        ),
    }
    let path_area = header_worktree_path_text_area(
        view.sidebar_width,
        u32::try_from(width).unwrap_or(u32::MAX),
        controls_space,
    );
    let path_line = header_worktree_path_line(
        font,
        &path,
        view.sidebar_width,
        width as u32,
        path_area.width,
    );
    if let Some(range) = view
        .worktree_path_selection
        .and_then(|selection| selection.line_range(0, &path))
        .filter(|range| !range.is_empty())
    {
        let (start, end) = path_line.columns(font, &path, range);
        fill_selection(
            canvas,
            path_area.x + start,
            path_area.y,
            (end - start).max(0),
            path_area.height,
        );
    }
    let path_color = theme.color(if view.hovered_worktree_path {
        palette.worktree_path_hover
    } else {
        palette.worktree_path
    });
    let path_baseline = information.map_or_else(
        || theme.metric(spacing.worktree_path_baseline),
        |top| top + theme.metric(43),
    );
    let path_size = theme.text(typography.worktree_path);
    draw_text(
        canvas,
        font,
        path_area.x,
        path_baseline,
        if view.worktree_opening {
            text("Opening…")
        } else {
            &path_line.drawn
        },
        path_size,
        path_color,
    );
    if view.hovered_worktree_path && !path_line.drawn.is_empty() {
        let underline_width = text_width(font, &path_line.drawn, path_size).round() as i32;
        fill_rect(
            canvas,
            path_area.x,
            path_baseline + 2,
            underline_width.max(1),
            1,
            path_color,
        );
    }
}

const HEADER_TOGGLE_MARK: &str = "•••";

/// What a reader calls the compact control of a narrow header: what it holds,
/// and the offer waiting among them, so that a chat's Try or Merge is never
/// hidden from someone who cannot see the control's colour.
pub(crate) fn header_toggle_name(offer: Option<&str>) -> String {
    match offer {
        Some(offer) => format!("{}: {offer}", text("Actions")),
        None => text("Actions").to_owned(),
    }
}

/// The definition site of a narrow header's compact control and its panel,
/// kept beside the renderer that draws them.
pub(crate) fn header_toggle_source() -> WidgetSource {
    widget_source!(Definition)
}

/// Renders the narrow-header toggle: outlined when idle, pressed when open, and colored like the
/// pending Try/Merge offer so waiting offers stay visible.
fn render_header_toggle(canvas: &mut Canvas<'_>, font: &Font, area: Area, view: &MutatorView) {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let theme = mutator_theme();
    let palette = &theme.palette().header;
    let offer = (!view.manager_open && !view.settings_open)
        .then(|| view.active_chat.map(|index| &view.chats[index]))
        .flatten()
        .and_then(|entry| {
            entry.header_candidate_action(
                view.merge_manager.snapshot.as_deref(),
                view.unreviewed_merge_held,
            )
        });
    let (look, color) = match offer {
        Some(action) => (
            looks::header::button(action.color()),
            theme.color(palette.button_label),
        ),
        None => (
            looks::header::settings(view.header_panel),
            theme.color(palette.settings_label),
        ),
    };
    draw_header_button(
        canvas,
        font,
        area,
        &look,
        State::REST.pressed(view.header_panel),
        area.y + theme.metric(23),
        HEADER_TOGGLE_MARK,
        theme.text(theme.typography().header.button),
        color,
    );
}

pub(crate) fn render_header_panel(
    canvas: &mut Canvas<'_>,
    width: i32,
    font: &Font,
    view: &MutatorView,
) {
    let Some(collapsed) = HeaderLayout::new(view.sidebar_width, width as u32).collapsed else {
        return;
    };
    {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        skins::on(canvas).popup(collapsed.panel, &looks::menu());
    }
    render_header_controls(canvas, width, font, view);
}

pub(crate) fn render_header_controls(
    canvas: &mut Canvas<'_>,
    width: i32,
    font: &Font,
    view: &MutatorView,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().header;
    let typography = &theme.typography().header;
    let button_size = theme.text(typography.button);
    let button_label = theme.color(palette.button_label);
    let controlled = (!view.manager_open && !view.settings_open)
        .then(|| view.active_chat.map(|index| &view.chats[index]))
        .flatten();
    let snapshot = view.merge_manager.snapshot.as_deref();
    let action = controlled
        .and_then(|entry| entry.header_candidate_action(snapshot, view.unreviewed_merge_held));
    let blocked_try = controlled
        .and_then(|entry| entry.header_blocked_try_reason(snapshot, view.unreviewed_merge_held));
    let candidate_advisory = controlled.and_then(ChatEntry::candidate_advisory);
    let action_present = action.is_some() || blocked_try.is_some();
    // The chats Stop and Settings act on: the open chat, or every selected
    // chat while several are shown, which is the only time any is.
    let header_chats: Vec<&ChatEntry> = controlled
        .into_iter()
        .chain(view.selected_chats.iter().map(|&index| &view.chats[index]))
        .collect();
    let stop_present = header_chats.iter().any(|entry| entry.agent_is_running());
    let settings_offered = view.chat_settings_offered && !header_chats.is_empty();
    if settings_offered {
        let area = header_settings_area(
            view.sidebar_width,
            u32::try_from(width).unwrap_or(u32::MAX),
            action_present,
            stop_present,
            view.changes_offered,
            view.vm.is_some(),
            view.watch_vm,
        );
        render_header_settings(
            canvas,
            font,
            &theme,
            area,
            header_chats
                .iter()
                .any(|entry| entry.chat.subagent_limit_pending),
            view.chat_settings_menu.is_some(),
        );
    }
    let point = header_point_area(
        view.sidebar_width,
        u32::try_from(width).unwrap_or(u32::MAX),
        action_present,
        stop_present,
    );
    draw_header_button(
        canvas,
        font,
        point,
        &looks::header::button(theme.color(if view.pointing {
            palette.pointing
        } else {
            palette.point
        })),
        State::REST.selected(view.pointing),
        point.y + 23,
        text(if view.pointing {
            "Pointing..."
        } else {
            "Point at..."
        }),
        button_size,
        button_label,
    );
    let takeover = header_takeover_area(
        view.sidebar_width,
        u32::try_from(width).unwrap_or(u32::MAX),
        action_present,
        stop_present,
    );
    // A Quarantine chat's agent never controls the person's windows, so its
    // header offers no Take Over at all.
    let quarantined = controlled.and_then(ChatEntry::quarantine);
    if quarantined.is_none() {
        draw_header_button(
            canvas,
            font,
            takeover,
            &looks::header::button(theme.color(palette.takeover)),
            State::REST,
            takeover.y + 23,
            if view
                .window_control
                .is_some_and(|state| !state.windows.is_empty())
            {
                text("Window control")
            } else {
                text("Take Over...")
            },
            button_size,
            button_label,
        );
    }
    if view.manager_open || view.settings_open {
        return;
    }
    if controlled.is_none() {
        if let Some(vm) = &view.vm {
            render_header_vm(canvas, font, width, vm, action_present, stop_present, view);
        }
        if stop_present {
            render_header_stop(
                view.sidebar_width,
                canvas,
                font,
                &theme,
                width,
                action_present,
            );
        }
        return;
    }
    if action_present {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        let theme = mutator_theme();
        let button_size = theme.text(theme.typography().header.button);
        let button_label = theme.color(theme.palette().header.button_label);
        let area = header_action_area(view.sidebar_width, u32::try_from(width).unwrap_or(u32::MAX));
        header_backdrop(canvas, area, &theme);
        draw_header_button(
            canvas,
            font,
            area,
            &looks::header::button(action.map_or(
                theme.color(theme.palette().button.disabled),
                CandidateAction::color,
            )),
            State::REST.disabled(action.is_none()),
            area.y + 23,
            if action == Some(CandidateAction::CancelMerge) && view.manager_operations_pending[0] {
                text("Cancelling…")
            } else if action == Some(CandidateAction::Try)
                && controlled.is_some_and(ChatEntry::try_builds_preview_first)
            {
                text(BUILD_PREVIEW_LABEL)
            } else {
                action.map_or(CandidateAction::Try.label(), CandidateAction::label)
            },
            button_size,
            if action.is_some() {
                button_label
            } else {
                theme.color(theme.palette().button.on_disabled)
            },
        );
    }
    if let Some(advisory) = candidate_advisory {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        let theme = mutator_theme();
        let palette = &theme.palette().header;
        let typography = &theme.typography().header;
        let area = header_candidate_advisory_area(
            view.sidebar_width,
            u32::try_from(width).unwrap_or(u32::MAX),
        );
        header_backdrop(canvas, area, &theme);
        skins::on(canvas).card(area, &looks::header::candidate_advisory(), State::REST);
        draw_header_control_label(
            canvas,
            font,
            area,
            area.y + 13,
            candidate_advisory_label(advisory),
            theme.text(typography.candidate_advisory),
            theme.color(palette.candidate_advisory_label),
        );
    }
    if let Some(vm) = &view.vm {
        render_header_vm(canvas, font, width, vm, action_present, stop_present, view);
    }
    if view.watch_vm {
        let area = header_watch_vm_area(
            view.sidebar_width,
            u32::try_from(width).unwrap_or(u32::MAX),
            action_present,
            stop_present,
            view.changes_offered,
        );
        draw_header_button(
            canvas,
            font,
            area,
            &looks::header::button(theme.color(palette.watch_vm)),
            State::REST,
            area.y + 23,
            text("Watch VM"),
            button_size,
            button_label,
        );
    }
    if view.changes_offered {
        let area = header_changes_area(
            view.sidebar_width,
            u32::try_from(width).unwrap_or(u32::MAX),
            action_present,
            stop_present,
        );
        draw_header_button(
            canvas,
            font,
            area,
            &looks::header::button(theme.color(if view.changed_files.is_some() {
                palette.changes_open
            } else {
                palette.changes
            })),
            State::REST.pressed(view.changed_files.is_some()),
            area.y + 23,
            text("Changes"),
            button_size,
            button_label,
        );
    }
    if stop_present {
        render_header_stop(
            view.sidebar_width,
            canvas,
            font,
            &theme,
            width,
            action_present,
        );
    }
}

/// Fill the full hit rectangle, including behind antialiased edges.
fn header_backdrop(canvas: &mut Canvas<'_>, area: Area, theme: &crate::MutatorTheme) {
    crate::fill_rect(
        canvas,
        area.x,
        area.y,
        area.width,
        area.height,
        theme.color(theme.palette().header.fill),
    );
}

fn render_header_vm(
    canvas: &mut Canvas<'_>,
    font: &Font,
    width: i32,
    vm: &VmControlView,
    action_present: bool,
    stop_present: bool,
    view: &MutatorView,
) {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let theme = mutator_theme();
    let area = header_vm_area(
        view.sidebar_width,
        u32::try_from(width).unwrap_or(u32::MAX),
        action_present,
        stop_present,
        view.changes_offered,
    );
    header_backdrop(canvas, area, &theme);
    draw_header_button(
        canvas,
        font,
        area,
        &looks::header::button(vm.color),
        State::REST,
        area.y + 23,
        &vm.label,
        theme.text(theme.typography().header.button),
        theme.color(theme.palette().header.button_label),
    );
}

fn render_header_stop(
    sidebar: i32,
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    width: i32,
    action_present: bool,
) {
    let area = header_stop_area(
        sidebar,
        u32::try_from(width).unwrap_or(u32::MAX),
        action_present,
    );
    draw_header_button(
        canvas,
        font,
        area,
        &looks::header::button(theme.color(theme.palette().header.stop)),
        State::REST,
        area.y + 23,
        text("Stop"),
        theme.text(theme.typography().header.button),
        theme.color(theme.palette().header.button_label),
    );
}

pub(super) fn render_window_controls(canvas: &mut Canvas<'_>, width: i32, view: &MutatorView) {
    render_window_controls_state(
        canvas,
        width,
        view.maximized,
        view.hovered_window_control,
        header_height(view.sidebar_width, width as u32),
    );
}

pub(crate) fn render_window_controls_state(
    canvas: &mut Canvas<'_>,
    width: i32,
    maximized: bool,
    hovered_window_control: Option<WindowControl>,
    clip_bottom: i32,
) {
    for control in WindowControl::ALL {
        let area = window_control_area(u32::try_from(width).unwrap_or(u32::MAX), control);
        let icon = match control {
            WindowControl::Minimize => Icon::Minimize,
            WindowControl::Maximize if maximized => Icon::Restore,
            WindowControl::Maximize => Icon::Maximize,
            WindowControl::Close => Icon::Close,
        };
        skins::on(canvas)
            .rows(0, clip_bottom)
            .title_button(&looks::header::window_control(
                skins::skin_area(area),
                icon,
                hovered_window_control == Some(control),
            ));
    }
}

fn render_header_quarantine(
    canvas: &mut Canvas<'_>,
    font: &Font,
    left: i32,
    baseline: i32,
    room: i32,
    identity: crate::frontend::quarantine::QuarantineIdentity<'_>,
    entry: &ChatEntry,
) {
    let size = themed_text(|typography| typography.header.workspace);
    let badge = crate::ui::view::panels_localization::text("quarantine.badge").to_uppercase();
    let pad = seeddesk_ui::appearance::metric(7);
    let badge_width = text_width(font.heading(), &badge, size).ceil() as i32 + pad * 2;
    let height = seeddesk_ui::appearance::metric(18);
    rounded_rect(
        canvas,
        left,
        baseline - seeddesk_ui::appearance::metric(13),
        badge_width,
        height,
        height / 2,
        themed(|palette| palette.header.notice),
    );
    draw_centered_text(
        canvas,
        font.heading(),
        left + badge_width / 2,
        baseline,
        &badge,
        size,
        themed(|palette| palette.header.notice_text),
    );
    let warnings = entry.quarantine_warnings().total_warnings();
    let summary = if warnings > 0 {
        crate::ui::view::panels_localization::plural(
            "quarantine.header.warnings",
            warnings,
            &[("count", &warnings.to_string())],
        )
    } else {
        crate::ui::view::panels_localization::text("quarantine.header.no_warnings").to_owned()
    };
    let line = format!(
        "{} · {} · {summary}",
        crate::frontend::quarantine::quarantine_role_label(identity.role()),
        entry.chat.agent.short_label()
    );
    let text_left = left + badge_width + seeddesk_ui::appearance::metric(10);
    draw_text(
        canvas,
        font,
        text_left,
        baseline,
        &fit_text_prefix(font, &line, (left + room - text_left).max(1), size),
        size,
        if warnings > 0 {
            themed(|palette| palette.status.attention)
        } else {
            themed(|palette| palette.header.workspace)
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use crate::DEFAULT_SIDEBAR_WIDTH;

    #[test]
    fn narrow_headers_reserve_the_worktree_information_below_every_action() {
        let previous = seeddesk_ui::appearance::current();
        for size in [
            seeddesk_ui::appearance::TextSize::default(),
            seeddesk_ui::appearance::TextSize::LARGEST,
        ] {
            let mut appearance = previous.clone();
            appearance.preferences.text_size = size;
            seeddesk_ui::appearance::adopt(appearance);
            let layout = HeaderLayout::new(230, 1280);
            assert!(layout.information_top.is_some());
            let path = header_worktree_path_area(230, 1280, layout.controls_space);
            assert!(path.width >= seeddesk_ui::appearance::metric(240));
            assert!(path.y + path.height <= layout.bottom);
            for control in layout.controls {
                assert!(
                    control.y + control.height < path.y,
                    "{control:?} overlaps {path:?}"
                );
            }
            let font = test_font();
            for text in ["/short", "/a/long/worktree/path/".repeat(30).as_str()] {
                let fitted = header_worktree_path_line(&font, text, 230, 1280, path.width);
                assert_eq!(fitted.byte_at(&font, text, 100_000.0), text.len());
                assert_eq!(
                    HeaderLayout::new(230, 1280),
                    layout,
                    "content never changes the reserved band"
                );
            }
        }
        seeddesk_ui::appearance::adopt(previous);
        let layout = HeaderLayout::new(230, 1800);
        assert!(layout.information_top.is_none());
        assert_eq!(layout.bottom, seeddesk_ui::appearance::metric(126));
        let path = header_worktree_path_area(230, 1800, layout.controls_space);
        assert_eq!(path.y, header_worktree_path_hit_top());
        assert_eq!(path.height, header_worktree_path_hit_height());
    }

    #[test]
    fn the_header_controls_pack_against_the_right_edge_without_overlapping() {
        let previous = seeddesk_ui::appearance::current();
        seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
        for stop in [false, true] {
            let point = header_point_area(DEFAULT_SIDEBAR_WIDTH, 1000, false, stop);
            let takeover = header_takeover_area(DEFAULT_SIDEBAR_WIDTH, 1000, false, stop);
            assert_eq!(
                1000 - (point.x + point.width / 2),
                71,
                "visual_constants.py MUTATOR_POINT_CENTER_FROM_RIGHT"
            );
            assert_eq!(
                1000 - (takeover.x + takeover.width / 2),
                290,
                "visual_constants.py MUTATOR_TAKEOVER_CENTER_FROM_RIGHT and _BESIDE_STOP"
            );
            assert_eq!(
                point.y + 23 - 6,
                95,
                "visual_constants.py MUTATOR_POINT_CENTER_Y"
            );
            assert!(takeover.x + takeover.width <= point.x);
            assert_eq!(point.x + point.width, 1000 - HEADER_ACTION_RIGHT);
        }
        seeddesk_ui::appearance::adopt(previous);
    }

    #[test]
    fn only_a_header_needing_three_rows_of_controls_folds_them() {
        use seeddesk_ui::appearance::{self, Snapshot};
        let previous = appearance::current();
        appearance::adopt(Snapshot::default());
        let sizes = HeaderSizes::read();
        let left = DEFAULT_SIDEBAR_WIDTH + appearance::metric(8);
        let rows = |width: u32| {
            let right = i32::try_from(width).unwrap() - HEADER_ACTION_RIGHT;
            HeaderLayout::flow(&sizes, left, right, sizes.action_top).rows
        };
        for width in [crate::INITIAL_WIDTH, 1000, 1280, 1800] {
            let layout = HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, width);
            assert!(layout.collapsed.is_none(), "{width} folded its controls");
            assert!(rows(width) <= HEADER_MOST_CONTROL_ROWS);
        }
        let threshold = (300..crate::INITIAL_WIDTH)
            .rev()
            .find(|width| {
                HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, *width)
                    .collapsed
                    .is_some()
            })
            .expect("some narrow width folds the controls");
        assert!(HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, threshold + 1)
            .collapsed
            .is_none());
        assert_eq!(rows(threshold + 1), HEADER_MOST_CONTROL_ROWS);
        assert!(rows(threshold) > HEADER_MOST_CONTROL_ROWS);
        // The phone-shaped window of a 1080-pixel-wide display at 200 %
        // folds them, and its header is no taller than a wide window's.
        let phone = HeaderLayout::new(180, 540);
        assert!(phone.collapsed.is_some());
        assert_eq!(phone.bottom, HeaderLayout::new(180, 1800).bottom);
        assert!(phone.information_top.is_none());
        appearance::adopt(previous);
    }

    #[test]
    fn reserved_slots_never_intersect_the_path_advisory_or_title() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        let previous = appearance::current();
        let font = test_font();
        let intersects = |a: Area, b: Area| {
            a.x < b.x + b.width
                && b.x < a.x + a.width
                && a.y < b.y + b.height
                && b.y < a.y + a.height
        };
        for size in TextSize::CHECKED {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.text_size = size;
            appearance::adopt(snapshot);
            for (sidebar, width) in [(280, 640), (230, 980), (230, 1280), (230, 1800)] {
                let layout = HeaderLayout::new(sidebar, width);
                let path = header_worktree_path_area(sidebar, width, layout.controls_space);
                let advisory = header_candidate_advisory_area(sidebar, width);
                let title = Area {
                    x: sidebar + 28,
                    y: header_title_baseline() - appearance::metric(30),
                    width: text_width(&font, "Mutator", appearance::text_pixels(25.0)).ceil()
                        as i32,
                    height: appearance::metric(36),
                };
                // A narrow header's open panel stands over the path and the
                // conversation alike, and answers presses before both; what
                // stands in the header itself is its compact control.
                if let Some(collapsed) = layout.collapsed {
                    assert!(
                        !intersects(collapsed.toggle, path),
                        "{size:?} {width}: the compact control overlaps path"
                    );
                    assert!(
                        !intersects(collapsed.toggle, title),
                        "{size:?} {width}: the compact control overlaps title"
                    );
                    assert!(collapsed.toggle.y + collapsed.toggle.height <= layout.bottom);
                }
                for (index, slot) in layout.controls.iter().enumerate() {
                    if let Some(collapsed) = layout.collapsed {
                        let panel = collapsed.panel;
                        assert!(
                            slot.x >= panel.x
                                && slot.y >= panel.y
                                && slot.x + slot.width <= panel.x + panel.width
                                && slot.y + slot.height <= panel.y + panel.height,
                            "{size:?} {width}: slot {index} stands outside the panel"
                        );
                    } else {
                        assert!(
                            !intersects(*slot, path),
                            "{size:?} {width}: slot {index} overlaps path"
                        );
                    }
                    assert!(
                        !intersects(*slot, advisory),
                        "{size:?} {width}: slot {index} overlaps advisory"
                    );
                    assert!(
                        !intersects(*slot, title),
                        "{size:?} {width}: slot {index} overlaps title"
                    );
                    for other in &layout.controls[index + 1..] {
                        assert!(!intersects(*slot, *other), "{slot:?} overlaps {other:?}");
                    }
                }
            }
        }
        appearance::adopt(previous);
    }

    #[test]
    fn candidate_hover_cards_follow_projected_upper_panel_anchors() {
        let font = test_font();
        let anchor = header_action_area(280, 640);
        let viewport = Area {
            x: 280,
            y: 40,
            width: 340,
            height: 320,
        };
        let bar = Scrollbar {
            x: 622,
            track_top: 40,
            track_height: 320,
            total: 600,
            visible: 320,
            offset: 0,
        };
        let content = ContentViewport {
            viewport,
            origin: 40,
            page_height: 720,
            scrollbar: bar,
        };
        for plain in [false, true] {
            let question = crate::QuestionViewport {
                plain,
                field_limit: 1,
                extra: 280,
                origin: 40,
                viewport,
                scrollbar: bar,
            };
            for projected in [
                upper_screen_area(anchor, Some(content), None),
                upper_screen_area(anchor, None, Some(question)),
            ] {
                for (card, lines) in [
                    blocked_try_tooltip_layout(projected, &font, 640, 480, "Unavailable here"),
                    candidate_detail_card_layout(projected, &font, 640, 480, BUILD_PREVIEW_DETAIL),
                    candidate_advisory_card_layout(projected, &font, 640, 480, "Large payload"),
                ] {
                    assert!(!lines.is_empty());
                    assert!(card.y >= projected.y + projected.height);
                    assert!(card.x >= 0 && card.x + card.width <= 640);
                    assert!(card.y + card.height <= 480);
                }
            }
        }
    }

    #[test]
    fn restart_warning_is_an_explicit_fixed_button() {
        let area = header_restart_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
        let center = (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        );
        assert_eq!(
            restart_control_target(
                center,
                DEFAULT_SIDEBAR_WIDTH,
                INITIAL_WIDTH,
                Some(RestartControlState::Ready)
            ),
            Some(ClickTarget::RestartSeedDesk)
        );
        assert_eq!(
            restart_control_target(center, DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, None),
            None
        );
        // A control that cannot act still owns its box, so a press on it does
        // nothing rather than reaching the title bar behind it.
        assert_eq!(
            restart_control_target(
                center,
                DEFAULT_SIDEBAR_WIDTH,
                INITIAL_WIDTH,
                Some(RestartControlState::Blocked)
            ),
            Some(ClickTarget::BlockedRestart)
        );
        assert!(ClickTarget::RestartSeedDesk.is_button());
        assert!(!ClickTarget::BlockedRestart.is_button());
        assert!(area.y + area.height < header_action_top());
        assert_eq!(RestartControlState::Ready.label(), "Restart SeedDesk");
        assert_eq!(
            RestartControlState::ReadyAfterBuild.label(),
            "Build and restart"
        );
        assert_eq!(RestartControlState::Blocked.label(), "Restart SeedDesk");
        assert_eq!(RestartControlState::Confirming.label(), "Confirm restart");
        assert_eq!(
            RestartControlState::ConfirmingWithBuild.label(),
            "Confirm build and restart"
        );
        assert_eq!(RestartControlState::Building.label(), "Building…");
        assert_eq!(RestartControlState::Restarting.label(), "Restarting…");
        let offered = [
            RestartControlState::Ready,
            RestartControlState::ReadyAfterBuild,
            RestartControlState::Blocked,
        ];
        for state in offered {
            let tooltip = state.tooltip();
            assert!(!tooltip.is_empty());
            assert!(!tooltip.contains("GateScope"), "{tooltip}");
        }
        assert_ne!(offered[0].tooltip(), offered[1].tooltip());
        assert_ne!(offered[1].tooltip(), offered[2].tooltip());
        assert!(RestartControlState::Blocked
            .tooltip()
            .contains("Commit or discard"));
    }

    /// A press aimed at close, maximize, minimize, the sound control, or the
    /// attention sign must never land on the whole-session restart: the
    /// control stands below that row and, with room, wholly to its left.
    #[test]
    fn restart_control_stands_clear_of_the_title_bar_control_row() {
        let row_bottom = WINDOW_CONTROL_TOP + WINDOW_CONTROL_SIZE;
        for (sidebar, width) in [
            (DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            (DEFAULT_SIDEBAR_WIDTH, 2560),
            (DEFAULT_SIDEBAR_WIDTH, 640),
            (MIN_SIDEBAR_WIDTH, 640),
            (MAX_SIDEBAR_WIDTH, INITIAL_WIDTH),
            (MAX_SIDEBAR_WIDTH, 920),
        ] {
            let area = header_restart_area(sidebar, width);
            assert!(
                area.y > row_bottom,
                "{sidebar}/{width}: the control sits below the title-bar controls"
            );
            assert!(area.y + area.height < header_action_top());
            let row: Vec<Area> = WindowControl::ALL
                .iter()
                .map(|control| window_control_area(width, *control))
                .chain([attention_badge_area(width)])
                .collect();
            for control in &row {
                let apart = area.x + area.width <= control.x
                    || control.x + control.width <= area.x
                    || area.y + area.height <= control.y
                    || control.y + control.height <= area.y;
                assert!(
                    apart,
                    "{sidebar}/{width}: the restart control overlaps a control at {control:?}"
                );
            }
            assert!(
                area.x + area.width + WINDOW_CONTROL_GAP
                    <= window_control_area(width, WindowControl::Minimize).x,
                "{sidebar}/{width}: never under minimize, maximize, or close"
            );
            let status_left = themed_metric(|s| s.header.status_left);
            let minimize = window_control_area(width, WindowControl::Minimize);
            assert!(
                area.x >= sidebar + status_left
                    || area.x + area.width + WINDOW_CONTROL_GAP == minimize.x,
                "{sidebar}/{width}: the window's name yields only to keep clear of minimize"
            );
            let room = header_status_room(sidebar, width, true);
            assert!(
                room == 0 || sidebar + status_left + room + HEADER_CONTROL_GAP <= area.x,
                "{sidebar}/{width}: the status stops short of the control"
            );
        }
        let roomy = header_restart_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
        assert_eq!(
            roomy.x + roomy.width + HEADER_CONTROL_GAP,
            attention_badge_area(INITIAL_WIDTH).x,
            "with room, the whole control row stands to its right"
        );
        assert_eq!(
            header_status_room(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, false),
            i32::try_from(INITIAL_WIDTH).unwrap()
                - HEADER_ACTION_RIGHT
                - DEFAULT_SIDEBAR_WIDTH
                - themed_metric(|s| s.header.status_left),
            "without the control the status may run to the header's margin"
        );
        assert!(
            header_status_room(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, true)
                < header_status_room(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, false)
        );
        assert_eq!(
            header_status_room(MAX_SIDEBAR_WIDTH, 920, true),
            0,
            "a squeezed status gives up entirely rather than running under the control"
        );
    }
    #[test]
    fn a_brand_new_chat_never_claims_to_have_a_recorded_conversation() {
        let dormant = SharedLiveness::Dormant;

        assert_eq!(
            header_workspace_state(None, &dormant, true, false, false),
            "new chat; write its first message to start it"
        );
        assert_eq!(
            header_workspace_state(None, &dormant, true, false, true),
            "new chat; its first message is starting it",
            "the interval while the first message prepares the worktree is still a new chat"
        );
        assert_eq!(
            header_workspace_state(None, &dormant, true, true, false),
            "recorded conversation; write to continue it",
            "a genuinely started dormant conversation keeps its resume instruction"
        );
    }

    #[test]
    fn a_new_chat_being_saved_reads_as_the_saved_chat_will() {
        assert_eq!(
            header_workspace_state(None, &SharedLiveness::NewChatPending, false, false, false),
            header_workspace_state(None, &SharedLiveness::Dormant, false, false, false),
            "the header must not change when the saved row replaces the placeholder"
        );
    }

    #[test]
    fn dormant_chat_offers_its_restored_build_without_starting_an_agent() {
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 73).unwrap();
        seeddesk_atomic_file::write(
            workspace.path.join("crates/seeddesk-desktop/src/main.rs"),
            "fn main() { println!(\"durable preview\"); }\n",
        )
        .unwrap();
        run_git(
            &workspace.path,
            &["add", "crates/seeddesk-desktop/src/main.rs"],
        );
        run_git(&workspace.path, &["commit", "-q", "-m", "durable preview"]);
        let head_oid = test_git_stdout(&workspace.path, &["rev-parse", "HEAD"]).unwrap();
        write_test_protected_build(&workspace, head_oid.trim());

        let store = ChatStore::open(&repository).unwrap();
        let claim = store
            .claim_chat_ownership(
                &workspace.identity,
                CrossProcessLockPurpose::ChatOwnershipHost,
            )
            .unwrap()
            .expect("claim dormant test chat");
        let agent = ChatAgent::chosen(AgentModel::CodexSol);
        let mut session = ChatSession::open(
            73,
            agent,
            workspace,
            ChatOwnership {
                store,
                _claim: claim,
            },
        )
        .unwrap();
        session.retains_dormant_build = true;
        let mut chat = Chat::new(agent);
        chat.status = ChatStatus::Ready;

        assert!(
            session.runner.is_none(),
            "restoring Try must start no agent"
        );
        assert_eq!(
            session.candidate_action(&chat, None, CandidateRequest::Ordinary),
            Some(CandidateAction::Try)
        );
        chat.live_subordinate_agents = 1;
        assert_eq!(
            session.candidate_action(&chat, None, CandidateRequest::Ordinary),
            None,
            "a retained candidate cannot be offered while a collaboration agent can still edit it"
        );
        chat.live_subordinate_agents = 0;
        assert_eq!(
            session.candidate_action(&chat, None, CandidateRequest::Ordinary),
            Some(CandidateAction::Try)
        );
    }

    #[test]
    fn a_chat_with_asset_repository_commits_is_offered_every_merge() {
        let app_work = |commits| crate::AppWorktreeWork {
            manual_integration_reasons: Vec::new(),
            repository: "our-apps".to_owned(),
            commits,
            uncommitted: false,
            head_oid: Some("2".repeat(40)),
            base_oid: Some("3".repeat(40)),
            changed_paths: vec!["hello/src/main.rs".to_owned()],
            path: PathBuf::from("/workspace/our-apps"),
            clone: PathBuf::from("/clones/our-apps"),
            base_branch: "main".to_owned(),
        };
        let offered = |eligibility: HotReloadEligibility,
                       commits: usize,
                       candidate: Option<&FrozenCandidate>,
                       request: CandidateRequest| {
            candidate_action_for_state(
                true,
                &WorkspaceAssessment {
                    root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                        paths: Vec::new(),
                    },
                    head_oid: "1".repeat(40),
                    proposal_base_oid: "0".repeat(40),
                    dirty: false,
                    changed_paths: Vec::new(),
                    eligibility,
                    base_advance: BaseAdvance::Commits(0),
                    app_work: vec![app_work(commits)],
                },
                BuildReadiness::Ready,
                candidate,
                None,
                None,
                request,
            )
        };
        let previewing = FrozenCandidate {
            repositories: Vec::new(),
            candidate_id: Some("preview".to_owned()),
            revision_oid: "1".repeat(40),
            base_oid: "0".repeat(40),
            previewed: true,
            activation_token: Some("token".to_owned()),
            activation_build_id: Some("b".repeat(40)),
            approved: false,
            proposal_id: None,
        };
        let stable = HotReloadEligibility::MergeWithoutPreview {
            source_refusal: None,
            stable_paths: vec!["src/compositor.rs".to_owned()],
        };
        for (eligibility, candidate, request, expected) in [
            (
                HotReloadEligibility::HotReloadable,
                None,
                CandidateRequest::Ordinary,
                Some(CandidateAction::Try),
            ),
            (
                HotReloadEligibility::HotReloadable,
                None,
                CandidateRequest::UnreviewedMerge,
                Some(CandidateAction::MergeUnreviewed),
            ),
            (
                HotReloadEligibility::HotReloadable,
                None,
                CandidateRequest::AutomaticMerge,
                Some(CandidateAction::MergeUnreviewed),
            ),
            (
                HotReloadEligibility::HotReloadable,
                Some(&previewing),
                CandidateRequest::Ordinary,
                Some(CandidateAction::Approve),
            ),
            (
                HotReloadEligibility::DocumentationOnly,
                None,
                CandidateRequest::Ordinary,
                Some(CandidateAction::MergeDocumentation),
            ),
            (
                stable,
                None,
                CandidateRequest::Ordinary,
                Some(CandidateAction::MergeUnreviewed),
            ),
        ] {
            assert_eq!(
                offered(eligibility.clone(), 0, candidate, request),
                expected,
                "{eligibility:?} {request:?} without app commits"
            );
            assert_eq!(
                offered(eligibility.clone(), 2, candidate, request),
                expected,
                "{eligibility:?} {request:?} with app commits"
            );
        }
    }

    #[test]
    fn try_action_requires_the_exact_head_build_before_it_is_enabled() {
        let workspace = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: "1".repeat(40),
            proposal_base_oid: "0".repeat(40),
            dirty: false,
            changed_paths: vec!["crates/seeddesk-desktop/src/main.rs".to_owned()],
            eligibility: HotReloadEligibility::HotReloadable,
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Required,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            None
        );
        let build_required = blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            false,
            None,
            None,
            None,
        )
        .expect("the missing proof keeps Try visible with an explanation");
        assert!(build_required.contains("exact commit"), "{build_required}");
        assert!(
            build_required.contains("run make check"),
            "{build_required}"
        );
        let build_running = blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            true,
            None,
            None,
            None,
        )
        .expect("the running build keeps Try visible with an explanation");
        assert!(build_running.contains("still running"), "{build_running}");
        assert!(
            build_running.contains("Wait for it to finish"),
            "{build_running}"
        );
        assert!(
            !build_running.contains("run make check"),
            "a build that is already running must not be requested again: {build_running}"
        );
        assert_eq!(
            blocked_try_reason_for_state(
                false,
                &workspace,
                BuildReadiness::Required,
                true,
                None,
                None,
                None,
            ),
            None,
            "candidate controls stay hidden while the chat is working"
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            Some(CandidateAction::Try)
        );
        assert_eq!(
            blocked_try_reason_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                false,
                None,
                None,
                None,
            ),
            None,
            "an enabled Try needs no disabled explanation"
        );

        let preview = FrozenCandidate {
            repositories: Vec::new(),
            candidate_id: Some("2".repeat(64)),
            revision_oid: workspace.head_oid.clone(),
            base_oid: workspace.proposal_base_oid.clone(),
            previewed: true,
            activation_token: Some("token".to_owned()),
            activation_build_id: Some("b".repeat(40)),
            approved: false,
            proposal_id: None,
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Required,
                Some(&preview),
                None,
                None,
                CandidateRequest::Ordinary,
            ),
            Some(CandidateAction::Approve),
            "a frozen active preview remains approvable if later build outputs change"
        );

        let mut released = preview.clone();
        release_preview_activation(&mut released);
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                Some(&released),
                None,
                None,
                CandidateRequest::Ordinary,
            ),
            Some(CandidateAction::Try),
            "releasing a stale preview claim returns Try so Super+W can be followed by another Try"
        );
        assert!(
            !candidate_claims_active_preview(&released),
            "a released claim must not keep drawing Approve"
        );
    }

    #[test]
    fn a_blocked_try_is_visible_but_absorbs_every_press_without_becoming_a_button() {
        let area = header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
        let center = (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        );
        let blocked = candidate_control_target(
            &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            center,
            None,
            true,
        )
        .expect("the visible disabled control owns its drawn area");
        assert_eq!(blocked, ClickTarget::BlockedTry);
        assert!(!blocked.is_button(), "disabled Try is never actionable");
        assert_eq!(
            press_outcome(Some(blocked), true),
            PressOutcome::Click,
            "the disabled control absorbs the press instead of dragging or maximizing the window"
        );

        assert_eq!(
            candidate_control_target(
                &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
                center,
                Some(CandidateAction::Try),
                true
            ),
            Some(ClickTarget::Candidate(CandidateAction::Try)),
            "the original enabled Try behavior wins whenever the host authorizes it"
        );
        assert_eq!(
            candidate_control_target(
                &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
                (f64::from(area.x - 1), f64::from(area.y)),
                None,
                true,
            ),
            None,
            "only the drawn disabled control owns a press"
        );
    }

    #[test]
    fn the_size_warning_is_attached_to_but_distinct_from_the_candidate_action() {
        let action = header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
        let advisory = header_candidate_advisory_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
        assert_eq!(advisory.x, action.x);
        assert_eq!(advisory.width, action.width);
        assert_eq!(
            advisory.y + advisory.height + HEADER_CANDIDATE_ADVISORY_GAP,
            action.y
        );
        let center = (
            f64::from(advisory.x + advisory.width / 2),
            f64::from(advisory.y + advisory.height / 2),
        );
        assert_eq!(
            candidate_advisory_target(
                &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
                center,
                true
            ),
            Some(ClickTarget::CandidateAdvisory)
        );
        assert!(ClickTarget::CandidateAdvisory.is_button());
        assert_eq!(
            candidate_advisory_target(
                &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
                center,
                false
            ),
            None
        );
        assert_eq!(
            candidate_control_target(
                &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
                center,
                Some(CandidateAction::Try),
                false
            ),
            None,
            "opening warning details cannot trigger the adjacent candidate action"
        );
    }

    /// Shift overrides a candidate control to merge an accepted revision without preview, both when
    /// Try is offered and when preview is blocked for this session.
    #[test]
    fn holding_shift_turns_the_candidate_control_into_an_unreviewed_merge() {
        let workspace = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: "1".repeat(40),
            proposal_base_oid: "0".repeat(40),
            dirty: false,
            changed_paths: vec!["crates/seeddesk-desktop/src/main.rs".to_owned()],
            eligibility: HotReloadEligibility::PreviewIncompatible {
                candidate: DesktopProtocolCompatibility {
                    contract_key: Some(seeddesk_desktop_contract::current()),
                    api_version: 34,
                    state_schema: 23,
                },
                running: DesktopProtocolCompatibility {
                    contract_key: Some(seeddesk_desktop_contract::current()),
                    api_version: 33,
                    state_schema: 22,
                },
            },
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::Ordinary,
            ),
            None,
            "an ordinary press must never authorize an activation that can only fail"
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::UnreviewedMerge,
            ),
            Some(CandidateAction::MergeUnreviewed),
            "the held modifier asks for the merge itself, which nothing about the mismatch stops"
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Required,
                None,
                None,
                None,
                CandidateRequest::UnreviewedMerge,
            ),
            None,
            "a merge without a preview still rests on the gate's exact attestation"
        );
        assert_eq!(
            candidate_action_for_state(
                false,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::UnreviewedMerge,
            ),
            None,
            "a busy chat draws no candidate action, held modifier or not"
        );
        let queued = FrozenCandidate {
            repositories: Vec::new(),
            candidate_id: None,
            revision_oid: workspace.head_oid.clone(),
            base_oid: workspace.proposal_base_oid.clone(),
            previewed: false,
            activation_token: None,
            activation_build_id: None,
            approved: true,
            proposal_id: Some("proposal-1".to_owned()),
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                Some(&queued),
                None,
                None,
                CandidateRequest::UnreviewedMerge,
            ),
            None,
            "an approved revision is drawn as queued rather than offered again"
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                Some(MergeRepairState::Pending),
                CandidateRequest::UnreviewedMerge,
            ),
            Some(CandidateAction::UseAsMergeRepair),
            "a chat bound to a merge repair answers with its repair control alone, and the override never reaches that decision"
        );

        // Cancelling a merge must clear proposal_id so the control offers the revision again and
        // only a fresh submission reopens the withdrawal record.
        let mut cancelled = queued.clone();
        release_merge_approval(&mut cancelled);
        assert_eq!(cancelled.proposal_id, None);
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                Some(&cancelled),
                None,
                None,
                CandidateRequest::UnreviewedMerge,
            ),
            Some(CandidateAction::MergeUnreviewed),
            "a cancelled merge is offered again rather than left as a control that can only fail"
        );

        // The disabled control's own explanation is where the person learns
        // that the modifier exists, and it says so only while it would act.
        let offered = blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            false,
            None,
            None,
            Some(CandidateAction::MergeUnreviewed),
        )
        .expect("the incompatible preview keeps a disabled control with its reason");
        assert!(offered.contains("desktop API 34"), "{offered}");
        assert!(offered.contains(UNREVIEWED_MERGE_HINT), "{offered}");
        assert!(offered.contains("Hold Shift"), "{offered}");
        assert!(offered.contains("Merge untested"), "{offered}");
        let unbuilt = blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            false,
            None,
            None,
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Required,
                None,
                None,
                None,
                CandidateRequest::UnreviewedMerge,
            ),
        )
        .expect("an unbuilt mismatch still explains itself");
        assert!(
            !unbuilt.contains(UNREVIEWED_MERGE_HINT) && !unbuilt.contains("Hold Shift"),
            "a control the modifier cannot enable must not promise the live override: {unbuilt}"
        );
        assert!(
            unbuilt.contains("has not passed the authoritative check")
                && unbuilt.contains("run make check")
                && unbuilt.contains("Merge untested"),
            "an unbuilt mismatch names the gate as what the merge is missing: {unbuilt}"
        );

        // Shift skips preview on an accepted Try revision; an already-running preview keeps Approve
        // (already seen), and stable-boundary already offers Merge untested.
        let previewable = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            eligibility: HotReloadEligibility::HotReloadable,
            ..workspace.clone()
        };
        let previewable_offer = |readiness, candidate: Option<&FrozenCandidate>, request| {
            candidate_action_for_state(
                true,
                &previewable,
                readiness,
                candidate,
                None,
                None,
                request,
            )
        };
        assert_eq!(
            previewable_offer(BuildReadiness::Ready, None, CandidateRequest::Ordinary),
            Some(CandidateAction::Try),
            "an ordinary press is still offered the preview"
        );
        assert_eq!(
            previewable_offer(
                BuildReadiness::Ready,
                None,
                CandidateRequest::UnreviewedMerge
            ),
            Some(CandidateAction::MergeUnreviewed),
            "the held modifier skips a preview this session could have shown"
        );
        assert_eq!(
            previewable_offer(
                BuildReadiness::Required,
                None,
                CandidateRequest::UnreviewedMerge
            ),
            None,
            "skipping the preview still rests on the gate's exact attestation"
        );
        let released = FrozenCandidate {
            candidate_id: Some("a".repeat(64)),
            approved: false,
            proposal_id: None,
            ..queued.clone()
        };
        assert_eq!(
            previewable_offer(
                BuildReadiness::Ready,
                Some(&released),
                CandidateRequest::UnreviewedMerge
            ),
            Some(CandidateAction::MergeUnreviewed),
            "a preview published earlier and no longer running can still be skipped"
        );
        let running = FrozenCandidate {
            previewed: true,
            activation_token: Some("550e8400-e29b-41d4-a716-446655440000".to_owned()),
            activation_build_id: Some("b".repeat(40)),
            ..released.clone()
        };
        for request in [
            CandidateRequest::Ordinary,
            CandidateRequest::UnreviewedMerge,
        ] {
            assert_eq!(
                previewable_offer(BuildReadiness::Ready, Some(&running), request),
                Some(CandidateAction::Approve),
                "a running preview is approved as seen, held modifier or not"
            );
        }
        assert_eq!(
            candidate_action_for_state(
                true,
                &previewable,
                BuildReadiness::Ready,
                None,
                None,
                Some(MergeRepairState::Pending),
                CandidateRequest::UnreviewedMerge,
            ),
            Some(CandidateAction::UseAsMergeRepair),
            "a repair chat keeps its own control; the override adds nothing to it"
        );
        let stable = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            eligibility: HotReloadEligibility::MergeWithoutPreview {
                source_refusal: None,
                stable_paths: vec!["src/compositor.rs".to_owned()],
            },
            ..workspace.clone()
        };
        for request in [
            CandidateRequest::Ordinary,
            CandidateRequest::UnreviewedMerge,
        ] {
            assert_eq!(
                candidate_action_for_state(
                    true,
                    &stable,
                    BuildReadiness::Ready,
                    None,
                    None,
                    None,
                    request,
                ),
                Some(CandidateAction::MergeUnreviewed),
                "a stable-boundary revision needs no held modifier to be merged"
            );
        }
        let manual = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            eligibility: HotReloadEligibility::ManualRequired {
                reasons: vec!["a symlink cannot be previewed".to_owned()],
            },
            ..workspace.clone()
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &manual,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::UnreviewedMerge,
            ),
            None,
            "a revision the merge manager could never integrate stays unoffered"
        );

        // Held, the control is an ordinary button: it answers a press as the
        // merge, and the semantic label follows the action it took.
        let area = header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
        let center = (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        );
        assert_eq!(
            candidate_control_target(
                &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
                center,
                Some(CandidateAction::MergeUnreviewed),
                true,
            ),
            Some(ClickTarget::Candidate(CandidateAction::MergeUnreviewed)),
            "the held control owns its own press rather than absorbing it"
        );
        assert!(ClickTarget::Candidate(CandidateAction::MergeUnreviewed).is_button());
    }

    #[test]
    fn a_current_base_protocol_mismatch_names_both_sides_and_the_canonical_restart() {
        let workspace = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: "1".repeat(40),
            proposal_base_oid: "0".repeat(40),
            dirty: false,
            changed_paths: vec!["apps/notepad/src/main.rs".to_owned()],
            eligibility: HotReloadEligibility::PreviewIncompatible {
                candidate: DesktopProtocolCompatibility {
                    contract_key: Some(seeddesk_desktop_contract::current()),
                    api_version: 34,
                    state_schema: 23,
                },
                running: DesktopProtocolCompatibility {
                    contract_key: Some(seeddesk_desktop_contract::current()),
                    api_version: 33,
                    state_schema: 22,
                },
            },
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        };
        let reason = blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            false,
            None,
            None,
            None,
        )
        .expect("the incompatible preview keeps a disabled Try");
        for expected in [
            "Candidate: desktop API 34, state schema 23.",
            "Running SeedDesk: desktop API 33, state schema 22.",
            "already has the current base",
            "Restart SeedDesk",
            "Mutator title bar",
        ] {
            assert!(
                reason.contains(expected),
                "missing {expected:?} in {reason:?}"
            );
        }
        assert!(
            !reason.contains("make check"),
            "an app-only rebuild cannot repair a protocol the current base already carries: {reason}"
        );

        let font = test_font();
        let (card, lines) = blocked_try_tooltip_layout(
            header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            &font,
            INITIAL_WIDTH,
            INITIAL_HEIGHT,
            &reason,
        );
        assert_eq!(
            lines.join(" "),
            reason,
            "the tooltip draws the exact reason"
        );
        assert!(card.x >= 0 && card.y >= 0);
        assert!(card.x + card.width <= i32::try_from(INITIAL_WIDTH).unwrap());
        assert!(card.y + card.height <= i32::try_from(INITIAL_HEIGHT).unwrap());
    }

    /// When unbuilt and mismatched, the explanation must name the missing gate so "another build
    /// cannot fix the mismatch" does not read as "never build".
    #[test]
    fn an_unbuilt_mismatch_at_the_current_base_names_the_gate_the_merge_is_missing() {
        let workspace = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: "1".repeat(40),
            proposal_base_oid: "0".repeat(40),
            dirty: false,
            changed_paths: vec!["crates/seeddesk-desktop/src/main.rs".to_owned()],
            eligibility: HotReloadEligibility::PreviewIncompatible {
                candidate: DesktopProtocolCompatibility {
                    contract_key: Some(seeddesk_desktop_contract::current()),
                    api_version: 34,
                    state_schema: 23,
                },
                running: DesktopProtocolCompatibility {
                    contract_key: Some(seeddesk_desktop_contract::current()),
                    api_version: 33,
                    state_schema: 22,
                },
            },
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        };
        let unbuilt = blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            false,
            None,
            None,
            None,
        )
        .expect("an unbuilt mismatch keeps a disabled Try with its reason");
        for expected in [
            "Candidate: desktop API 34, state schema 23.",
            "another build cannot fix the mismatch",
            "Restart SeedDesk in the Mutator title bar",
            "has not passed the authoritative check",
            "run make check after committing every intended change",
            "Merge untested",
        ] {
            assert!(
                unbuilt.contains(expected),
                "missing {expected:?} in {unbuilt:?}"
            );
        }
        assert!(
            !unbuilt.contains(UNREVIEWED_MERGE_HINT),
            "the live override is promised only while it would act: {unbuilt}"
        );

        let running = blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            true,
            None,
            None,
            None,
        )
        .expect("a running build keeps a disabled Try with its reason");
        for expected in [
            "this build cannot fix the mismatch",
            "still running",
            "wait for it to finish",
            "Merge untested",
        ] {
            assert!(
                running.contains(expected),
                "missing {expected:?} in {running:?}"
            );
        }
        assert!(
            !running.contains("run make check"),
            "a build that is already running must not be requested again: {running}"
        );
        assert!(!running.contains(UNREVIEWED_MERGE_HINT), "{running}");

        let font = test_font();
        for reason in [&unbuilt, &running] {
            let (card, lines) = blocked_try_tooltip_layout(
                header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
                &font,
                INITIAL_WIDTH,
                INITIAL_HEIGHT,
                reason,
            );
            assert_eq!(
                lines.join(" "),
                *reason,
                "the tooltip draws the exact reason"
            );
            assert!(card.x >= 0 && card.y >= 0);
            assert!(card.x + card.width <= i32::try_from(INITIAL_WIDTH).unwrap());
            assert!(card.y + card.height <= i32::try_from(INITIAL_HEIGHT).unwrap());
        }
    }

    #[test]
    fn a_stale_protocol_mismatch_tells_the_person_to_wait_for_the_chat_update() {
        let workspace = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: "1".repeat(40),
            proposal_base_oid: "0".repeat(40),
            dirty: false,
            changed_paths: vec!["crates/seeddesk-desktop/src/main.rs".to_owned()],
            eligibility: HotReloadEligibility::PreviewIncompatible {
                candidate: DesktopProtocolCompatibility {
                    contract_key: Some(seeddesk_desktop_contract::current()),
                    api_version: 32,
                    state_schema: 21,
                },
                running: DesktopProtocolCompatibility {
                    contract_key: Some(seeddesk_desktop_contract::current()),
                    api_version: 33,
                    state_schema: 22,
                },
            },
            base_advance: BaseAdvance::Commits(2),
            app_work: Vec::new(),
        };
        let reason = blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            false,
            None,
            None,
            None,
        )
        .expect("the stale preview keeps a disabled Try");
        assert!(reason.contains("behind its current base"), "{reason}");
        assert!(
            reason.contains("updates the chat and rebuilds it"),
            "{reason}"
        );
        assert!(!reason.contains("sudo make run"), "{reason}");
    }

    #[test]
    fn stable_boundary_workspace_offers_merge_unreviewed_instead_of_try() {
        let workspace = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: "1".repeat(40),
            proposal_base_oid: "0".repeat(40),
            dirty: false,
            changed_paths: vec!["src/compositor.rs".to_owned()],
            eligibility: HotReloadEligibility::MergeWithoutPreview {
                source_refusal: None,
                stable_paths: vec!["src/compositor.rs".to_owned()],
            },
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Required,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            None,
            "an untested merge still requires the brokered gate on the exact head"
        );
        assert_eq!(
            candidate_action_for_state(
                false,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            None,
            "a busy chat draws no candidate action"
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            Some(CandidateAction::MergeUnreviewed)
        );

        let queued = FrozenCandidate {
            repositories: Vec::new(),
            candidate_id: None,
            revision_oid: workspace.head_oid.clone(),
            base_oid: workspace.proposal_base_oid.clone(),
            previewed: false,
            activation_token: None,
            activation_build_id: None,
            approved: true,
            proposal_id: Some("proposal-1".to_owned()),
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                Some(&queued),
                None,
                None,
                CandidateRequest::Ordinary,
            ),
            None,
            "an approved untested merge is drawn as queued, not as another button"
        );

        let identity = "0000000000000000000000000000000f";
        let chat_id = format!("mutator/{identity}/chat-3");
        let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
        snapshot.proposals = vec![test_proposal(&chat_id, ProposalStatus::Queued)];
        assert_eq!(
            displayed_candidate_action(None, Some(&snapshot), identity),
            Some(CandidateAction::CancelMerge),
            "a still-queued proposal is the header control even without a host offer"
        );
        assert_eq!(
            displayed_candidate_action(
                Some(CandidateAction::MergeUnreviewed),
                Some(&snapshot),
                identity
            ),
            Some(CandidateAction::CancelMerge),
            "taking the queued work back outranks submitting it again"
        );

        snapshot.proposals = vec![test_proposal(
            &chat_id,
            ProposalStatus::Integrated {
                integration_oid: "b".repeat(40),
            },
        )];
        assert_eq!(
            displayed_candidate_action(None, Some(&snapshot), identity),
            None,
            "a merged proposal can no longer be cancelled"
        );
        snapshot.proposals = vec![test_proposal(&chat_id, ProposalStatus::Integrating)];
        assert_eq!(
            displayed_candidate_action(None, Some(&snapshot), identity),
            None,
            "work the manager has already picked up is no longer cancellable"
        );
        assert_eq!(CandidateAction::CancelMerge.label(), "Cancel merge");
        assert_eq!(
            BUILD_PREVIEW_LABEL, "Build preview",
            "the Try control's name where its press builds the preview's runtime first"
        );
    }

    #[test]
    fn markdown_only_workspace_offers_merge_documentation_without_try() {
        let workspace = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: "1".repeat(40),
            proposal_base_oid: "0".repeat(40),
            dirty: false,
            changed_paths: vec!["docs/EXACT.md".to_owned()],
            eligibility: HotReloadEligibility::DocumentationOnly,
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Required,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            None
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            Some(CandidateAction::MergeDocumentation)
        );
        assert_eq!(
            candidate_action_for_state(
                false,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            None,
            "a busy chat offers no merge action"
        );
    }

    #[test]
    fn broker_gated_repair_chat_offers_only_use_as_merge_repair() {
        let workspace = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: "1".repeat(40),
            proposal_base_oid: "0".repeat(40),
            dirty: false,
            changed_paths: vec!["src/compositor.rs".to_owned()],
            eligibility: HotReloadEligibility::MergeWithoutPreview {
                source_refusal: None,
                stable_paths: vec!["src/compositor.rs".to_owned()],
            },
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Required,
                None,
                None,
                Some(MergeRepairState::Pending),
                CandidateRequest::Ordinary,
            ),
            None
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                Some(MergeRepairState::Pending),
                CandidateRequest::Ordinary,
            ),
            Some(CandidateAction::UseAsMergeRepair)
        );
        assert_eq!(
            candidate_action_for_state(
                false,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                Some(MergeRepairState::Pending),
                CandidateRequest::Ordinary,
            ),
            None
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                None,
                None,
                Some(MergeRepairState::Concluded),
                CandidateRequest::Ordinary,
            ),
            None,
            "a repair action disappears as soon as the manager accepts or otherwise concludes it"
        );

        let mut dirty = workspace.clone();
        dirty.dirty = true;
        dirty.eligibility = HotReloadEligibility::CommitRequired;
        assert_eq!(
            candidate_action_for_state(
                true,
                &dirty,
                BuildReadiness::Ready,
                None,
                None,
                Some(MergeRepairState::Pending),
                CandidateRequest::Ordinary,
            ),
            None,
            "a stale gate attestation must not offer a dirty repair worktree"
        );

        let mut manual = workspace;
        manual.eligibility = HotReloadEligibility::ManualRequired {
            reasons: vec!["proposal contains a non-regular tree entry".to_owned()],
        };
        assert_eq!(
            candidate_action_for_state(
                true,
                &manual,
                BuildReadiness::Ready,
                None,
                None,
                Some(MergeRepairState::Pending),
                CandidateRequest::Ordinary,
            ),
            None,
            "a broker gate does not override the manager's mechanical input rules"
        );
    }

    #[test]
    fn larger_typography_keeps_restart_and_path_targets_in_their_drawn_bands() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        for size in TextSize::CHECKED {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.text_size = size;
            appearance::adopt(snapshot);
            let restart = header_restart_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
            assert!(restart.y + restart.height <= header_action_top());
            let path_baseline = themed_metric(|s| s.header.worktree_path_baseline);
            assert!(header_worktree_path_hit_top() <= path_baseline);
            assert!(
                path_baseline < header_worktree_path_hit_top() + header_worktree_path_hit_height()
            );
            let point = (
                f64::from(restart.x + restart.width / 2),
                f64::from(restart.y + restart.height / 2),
            );
            assert_eq!(
                restart_control_target(
                    point,
                    DEFAULT_SIDEBAR_WIDTH,
                    INITIAL_WIDTH,
                    Some(RestartControlState::Ready)
                ),
                Some(ClickTarget::RestartSeedDesk)
            );
        }
    }
}
