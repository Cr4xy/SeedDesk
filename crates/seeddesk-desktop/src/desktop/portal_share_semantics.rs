//! Semantic Stop controls retain the complete approved public session. Their
//! geometry describes the indicator, but never decides which sharing ends.

use super::*;
use seeddesk_ui::accessibility::WindowSnapshot;

const STOP_PREFIX: &str = "portal-share-stop:";

struct StopTarget {
    id: String,
    window: u32,
    target: PortalShareTarget,
}

struct StopTargets {
    namespace: uuid::Uuid,
    next: Option<u64>,
    live: Vec<StopTarget>,
}

impl Default for StopTargets {
    fn default() -> Self {
        Self {
            namespace: uuid::Uuid::new_v4(),
            next: Some(0),
            live: Vec::new(),
        }
    }
}

thread_local! {
    // Presentation identities only. No capture, frame or transport is owned
    // here, and a replacement generation starts with a different namespace.
    static TARGETS: RefCell<StopTargets> = RefCell::new(StopTargets::default());
}

fn synchronize(state: &DesktopState) {
    let current = portal_share_targets(state);
    TARGETS.with(|targets| {
        let targets = &mut *targets.borrow_mut();
        targets.live.retain(|entry| current.contains(&entry.target));
        for target in current {
            if targets.live.iter().any(|entry| entry.target == target) {
                continue;
            }
            let Some(serial) = targets.next else {
                // Exhaustion of the actual identifier representation never
                // wraps an old control into a new sharing authority.
                continue;
            };
            targets.next = serial.checked_add(1);
            let id = format!("{STOP_PREFIX}{}:{serial}", targets.namespace);
            let window = id.bytes().fold(0x811c_9dc5u32, |hash, byte| {
                (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
            });
            targets.live.push(StopTarget { id, window, target });
        }
    });
}

pub(super) fn is_stop(control_id: Option<&str>) -> bool {
    control_id.is_some_and(|id| id.starts_with(STOP_PREFIX))
}

/// Every recognized ID, including a retired one, stays on this dispatch path.
/// A missing target can never become a click on whatever occupies its old row.
const STOP_ACTION: WidgetSite = widget_site!(Action);

pub(super) fn press(state: &mut DesktopState, control_id: Option<&str>) -> DesktopAction {
    let route = InteractionRoute::of(state);
    if route.pointer() != InteractionOwner::Shell || route.keyboard() != InteractionOwner::Shell {
        return DesktopAction::None;
    }
    let target = TARGETS.with(|targets| {
        targets
            .borrow()
            .live
            .iter()
            .find(|entry| Some(entry.id.as_str()) == control_id)
            .map(|entry| entry.target.clone())
    });
    let action = target.map_or(DesktopAction::None, |target| {
        stop_portal_share_target(state, &target)
    });
    synchronize(state);
    action
}

fn source_name(state: &DesktopState, source: &DesktopCaptureSource) -> String {
    match source {
        DesktopCaptureSource::DesktopRegion { .. } => "Desktop region".to_owned(),
        DesktopCaptureSource::Monitor { display, .. } => format!("Screen {display}"),
        DesktopCaptureSource::Window { window, .. } => state
            .windows
            .iter()
            .find(|candidate| candidate.id == *window)
            .filter(|candidate| !candidate.title.is_empty())
            .map_or_else(
                || "Window".to_owned(),
                |window| format!("Window {}", window.title),
            ),
    }
}

struct ShareSurface {
    window: u32,
    title: String,
    bounds: Rect,
    size: (i32, i32),
    stop: WidgetInventoryNode,
}

fn surfaces(state: &DesktopState) -> Vec<ShareSurface> {
    synchronize(state);
    let route = InteractionRoute::of(state);
    if route.pointer() != InteractionOwner::Shell || route.keyboard() != InteractionOwner::Shell {
        return Vec::new();
    }
    let rows = portal_indicator_rows(state);
    TARGETS.with(|targets| {
        targets
            .borrow()
            .live
            .iter()
            .filter_map(|entry| {
                // Held, ended rows are never repurposed for a replacement
                // share. The domain target, rather than this row, owns Stop.
                let row = rows
                    .iter()
                    .find(|row| row.available && row.capture == entry.target.capture)?;
                let output = row.output.index(state)?;
                let title = format!("{}: {}", entry.target.application, entry.target.kind);
                // The action names the whole approved set. Its authority
                // retains every source, without repeating every title inside
                // one control's label and overflowing the reader's envelope.
                let label = if let [source] = entry.target.sources.as_slice() {
                    format!(
                        "Stop {} for {}: {}",
                        entry.target.kind.to_lowercase(),
                        entry.target.application,
                        source_name(state, source)
                    )
                } else {
                    format!(
                        "Stop {} for {}",
                        entry.target.kind, entry.target.application
                    )
                };
                Some(ShareSurface {
                    window: entry.window,
                    title,
                    bounds: row.rectangle,
                    size: (state.outputs[output].width, state.outputs[output].height),
                    stop: WidgetInventoryNode {
                        control_id: Some(entry.id.clone()),
                        value: None,
                        parent: None,
                        label,
                        role: "button".to_owned(),
                        interaction: WidgetInteractionState {
                            interactive: true,
                            enabled: true,
                            supports_press: true,
                            focused: None,
                            checked: None,
                            selected: None,
                            expanded: None,
                        },
                        sources: vec![STOP_ACTION.source()],
                        region: WidgetRegion::logical(row.stop),
                    },
                })
            })
            .collect()
    })
}

pub(super) fn ring_stops(state: &DesktopState) -> Vec<WidgetInventoryNode> {
    surfaces(state)
        .into_iter()
        .map(|surface| surface.stop)
        .collect()
}

/// Allocate within the reader's actual u32 window namespace, avoiding both
/// ordinary shell surfaces and other shares in this same published snapshot.
fn window_id(preferred: u32, reserved: &mut BTreeSet<u32>) -> Option<u32> {
    let mut candidate = preferred;
    loop {
        if reserved.insert(candidate) {
            return Some(candidate);
        }
        candidate = candidate.wrapping_add(1);
        if candidate == preferred {
            return None;
        }
    }
}

pub(super) fn reader_windows(
    state: &DesktopState,
    reserved: &mut BTreeSet<u32>,
) -> Vec<WindowSnapshot> {
    surfaces(state)
        .into_iter()
        .filter_map(|surface| {
            let id = window_id(surface.window, reserved)?;
            let mut stop = surface.stop;
            stop.parent = Some(0);
            stop.interaction.focused = Some(ring_stands_on(state, &stop));
            let focused = stop.interaction.focused == Some(true);
            let mut panel = stop.clone();
            panel.control_id = None;
            panel.parent = None;
            panel.role = "panel".to_owned();
            panel.label.clone_from(&surface.title);
            panel.region = WidgetRegion::logical(surface.bounds);
            panel.interaction.interactive = false;
            panel.interaction.supports_press = false;
            panel.interaction.focused = None;
            let description = serde_json::json!({ "nodes_complete": true, "nodes": [panel, stop] });
            Some(WindowSnapshot::new(
                id,
                &surface.title,
                focused,
                surface.size,
                Some(&description),
            ))
        })
        .collect()
}
