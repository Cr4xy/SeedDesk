//! Semantic widget inspection and bounded UI waits.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::desktop_protocol::SCENE_UNITS_PER_PIXEL;
use seeddesk_core::widget_inspection::{
    validate_ui_inventory, validate_widget_selection, UiInventory, UiInventorySource,
    UiInventorySourceStatus, WidgetInventoryNode, WidgetSelection, MAX_WIDGET_INSPECTION_BYTES,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::super::display::WAYLAND_PROBE_PATH;
use super::super::guest::Guest;
use super::super::guest::GUEST_COMMAND_TIMEOUT;
use super::super::process::bounded;
use super::super::process::shell_quote;
use super::super::process::without_host_paths;
use super::super::request::VmRequestStop;
use super::keyboard::interruptible_input_wait;
use super::observation::waited_millis;
use super::pointer::click;
use super::pointer::pointer_fields;
use crate::vm_bridge::{
    VmPointerButton, VmPortalOutcome, VmPortalReply, VmUiCondition, MAX_UI_HANDLE_BYTES,
};
use crate::vm_lease::VmAuthority;

pub(in super::super) const GUEST_WIDGET_PICK_STATE: &str =
    "/run/user/$(id -u)/seeddesk-vm-widget-pick";
pub(in super::super) const WIDGET_PICK_TIMEOUT: Duration = Duration::from_secs(20);
const GUEST_WIDGET_PICK: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_guest_widget_pick");
const GUEST_UI_WAIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_guest_ui_wait");
pub(in super::super) const UI_INVENTORY_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Copy)]
pub(in super::super) struct InventorySelector<'a> {
    pub(in super::super) application_id: Option<&'a str>,
    pub(in super::super) role: Option<&'a str>,
    pub(in super::super) label: Option<&'a str>,
    pub(in super::super) interactive: Option<bool>,
    pub(in super::super) enabled: Option<bool>,
    pub(in super::super) supports_press: Option<bool>,
    pub(in super::super) focused: Option<bool>,
    pub(in super::super) checked: Option<bool>,
    pub(in super::super) selected: Option<bool>,
    pub(in super::super) expanded: Option<bool>,
}

impl InventorySelector<'_> {
    fn is_empty(self) -> bool {
        self.application_id.is_none()
            && self.role.is_none()
            && self.label.is_none()
            && self.interactive.is_none()
            && self.enabled.is_none()
            && self.supports_press.is_none()
            && self.focused.is_none()
            && self.checked.is_none()
            && self.selected.is_none()
            && self.expanded.is_none()
    }

    fn json(self) -> Value {
        json!({
            "application_id": self.application_id,
            "role": self.role,
            "label": self.label,
            "interactive": self.interactive,
            "enabled": self.enabled,
            "supports_press": self.supports_press,
            "focused": self.focused,
            "checked": self.checked,
            "selected": self.selected,
            "expanded": self.expanded,
        })
    }
}

pub(in super::super) fn read_ui_inventory(
    guest: &Guest,
    stop: &VmRequestStop<'_>,
) -> Result<UiInventory> {
    read_ui_inventory_with_timeout(guest, UI_INVENTORY_TIMEOUT, stop)
}

fn read_ui_inventory_with_timeout(
    guest: &Guest,
    timeout: Duration,
    stop: &VmRequestStop<'_>,
) -> Result<UiInventory> {
    stop.ensure_running("before semantic UI inventory")?;
    let timeout = timeout
        .max(Duration::from_millis(1))
        .min(UI_INVENTORY_TIMEOUT);
    // Let the guest-side deadline speak first on ordinary runs while the host
    // transport remains the final bound if SSH or the guest itself stalls.
    let remote_millis = u64::try_from(timeout.as_millis())
        .unwrap_or(u64::MAX)
        .saturating_sub(100)
        .clamp(1, 8_000);
    let remote_timeout = format!("{}.{:03}s", remote_millis / 1_000, remote_millis % 1_000);
    let output = guest.ssh_while_authorized(
        &format!("timeout {remote_timeout} /opt/seeddesk/seeddeskctl ui-inventory"),
        timeout,
        stop,
    )?;
    if !output.status.success() {
        bail!(
            "read semantic UI inventory failed with status {}: {}",
            output.status,
            bounded(&String::from_utf8_lossy(&output.stderr), 512)
        );
    }
    ensure!(
        output.stdout.len() <= MAX_WIDGET_INSPECTION_BYTES,
        "semantic UI inventory exceeds its byte limit"
    );
    let inventory: UiInventory =
        serde_json::from_slice(&output.stdout).context("decode semantic UI inventory")?;
    validate_ui_inventory(&inventory).context("validate semantic UI inventory")?;
    Ok(inventory)
}

fn node_revision(
    source: &UiInventorySource,
    nodes: &[WidgetInventoryNode],
    index: usize,
) -> Result<String> {
    let mut lineage = Vec::new();
    let mut cursor = Some(index);
    while let Some(at) = cursor {
        let node = nodes
            .get(at)
            .context("semantic UI node lineage escaped its source")?;
        // Count prior identical siblings as the handle discriminator: duplicate siblings are
        // distinct controls, and an earlier insertion intentionally invalidates the handle because
        // the UI changed.
        let occurrence = nodes[..at]
            .iter()
            .filter(|candidate| *candidate == node)
            .count();
        lineage.push((
            &node.label,
            &node.role,
            &node.interaction,
            &node.sources,
            &node.region,
            occurrence,
        ));
        cursor = node.parent;
    }
    lineage.reverse();
    let encoded = serde_json::to_vec(&(
        &source.application_id,
        source.window,
        &source.build_id,
        lineage,
    ))?;
    Ok(seeddesk_core::digest::hex(Sha256::digest(encoded)))
}

fn ui_handle(guest: &Guest, inventory: &UiInventory, revision: &str) -> String {
    format!(
        "ui:{}:{}:{}:{revision}",
        guest.authority.epoch, guest.authority.incarnation, inventory.session_id
    )
}

fn node_json(
    guest: &Guest,
    inventory: &UiInventory,
    source_index: usize,
    node_index: usize,
) -> Result<Value> {
    let source = inventory
        .sources
        .get(source_index)
        .context("semantic UI source index escaped its inventory")?;
    let node = source
        .nodes
        .get(node_index)
        .context("semantic UI node index escaped its source")?;
    let revision = node_revision(source, &source.nodes, node_index)?;
    Ok(json!({
        "handle": ui_handle(guest, inventory, &revision),
        "handle_revision": revision,
        "source_index": source_index,
        "node_index": node_index,
        "application_id": source.application_id,
        "window": source.window,
        "node": node,
    }))
}

pub(in super::super) fn ui_inventory_json(guest: &Guest, inventory: &UiInventory) -> Result<Value> {
    let mut sources = Vec::with_capacity(inventory.sources.len());
    for (source_index, source) in inventory.sources.iter().enumerate() {
        let mut nodes = Vec::with_capacity(source.nodes.len());
        for node_index in 0..source.nodes.len() {
            nodes.push(node_json(guest, inventory, source_index, node_index)?);
        }
        sources.push(json!({
            "application_id": source.application_id,
            "window": source.window,
            "status": source.status,
            "build_id": source.build_id,
            "nodes_total": source.nodes_total,
            "nodes_complete": source.nodes_complete,
            "nodes": nodes,
        }));
    }
    Ok(json!({
        "schema": inventory.schema,
        "scope": {
            "epoch": guest.authority.epoch,
            "incarnation": guest.authority.incarnation,
            "session_id": inventory.session_id,
            "ui_revision": inventory.ui_revision,
        },
        "revision_oid": guest.revision_oid,
        "accepted": guest.accepted,
        "sequence": inventory.sequence,
        "broker_build_id": inventory.broker_build_id,
        "desktop_build_id": inventory.desktop_build_id,
        "coordinate_space": "desktop_scene",
        "scene_units_per_logical_pixel": SCENE_UNITS_PER_PIXEL,
        "sources_total": inventory.sources_total,
        "sources_complete": inventory.sources_complete,
        "complete": inventory.complete,
        "sources": sources,
    }))
}

pub(in super::super) fn inventory_ui(
    guest: &Guest,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let inventory = read_ui_inventory(guest, stop)?;
    let status = if inventory.complete {
        "complete"
    } else {
        "incomplete"
    };
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "SeedDesk returned a {status} bounded semantic inventory with {} source(s) and {} node(s).",
            inventory.sources.len(),
            inventory.sources.iter().map(|source| source.nodes.len()).sum::<usize>()
        ),
        json!({"inventory": ui_inventory_json(guest, &inventory)?}),
    ))
}

fn inventory_node_matches(
    source: &UiInventorySource,
    node: &WidgetInventoryNode,
    selector: InventorySelector<'_>,
) -> bool {
    selector
        .application_id
        .is_none_or(|application_id| source.application_id == application_id)
        && selector.role.is_none_or(|role| node.role == role)
        && selector.label.is_none_or(|label| node.label == label)
        && selector
            .interactive
            .is_none_or(|value| node.interaction.interactive == value)
        && selector
            .enabled
            .is_none_or(|value| node.interaction.enabled == value)
        && selector
            .supports_press
            .is_none_or(|value| node.interaction.supports_press == value)
        && selector
            .focused
            .is_none_or(|value| node.interaction.focused == Some(value))
        && selector
            .checked
            .is_none_or(|value| node.interaction.checked == Some(value))
        && selector
            .selected
            .is_none_or(|value| node.interaction.selected == Some(value))
        && selector
            .expanded
            .is_none_or(|value| node.interaction.expanded == Some(value))
}

fn matching_inventory_nodes(
    guest: &Guest,
    inventory: &UiInventory,
    selector: InventorySelector<'_>,
) -> Result<Vec<Value>> {
    let mut matches = Vec::new();
    for (source_index, source) in inventory.sources.iter().enumerate() {
        for (node_index, node) in source.nodes.iter().enumerate() {
            if inventory_node_matches(source, node, selector) {
                matches.push(node_json(guest, inventory, source_index, node_index)?);
            }
        }
    }
    Ok(matches)
}

fn inventory_absence_is_conclusive(
    inventory: &UiInventory,
    selector: InventorySelector<'_>,
) -> bool {
    let Some(application_id) = selector.application_id else {
        return inventory.complete;
    };
    inventory.sources_complete
        && inventory
            .sources
            .iter()
            .filter(|source| source.application_id == application_id)
            .all(|source| source.status == UiInventorySourceStatus::Complete)
}

pub(in super::super) fn wait_for_ui_inventory(
    guest: &Guest,
    selector: InventorySelector<'_>,
    condition: VmUiCondition,
    timeout_ms: u64,
    poll_ms: u64,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    ensure!(
        !selector.is_empty(),
        "a semantic UI wait requires a selector"
    );
    let started = GUEST_UI_WAIT.now();
    let deadline = started + Duration::from_millis(timeout_ms);
    let mut attempts = 0_u32;
    let mut last_inventory = None;
    let mut last_matches = Vec::new();
    let mut last_error: Option<String>;
    loop {
        stop.ensure_running("while waiting for semantic UI inventory")?;
        attempts = attempts.saturating_add(1);
        let remaining = deadline
            .saturating_duration_since(GUEST_UI_WAIT.now())
            .max(Duration::from_millis(1));
        match read_ui_inventory_with_timeout(guest, remaining, stop) {
            Ok(inventory) => {
                let matches = matching_inventory_nodes(guest, &inventory, selector)?;
                let matched = match condition {
                    VmUiCondition::Present => !matches.is_empty(),
                    VmUiCondition::Absent => {
                        matches.is_empty() && inventory_absence_is_conclusive(&inventory, selector)
                    }
                };
                if matched {
                    return Ok(VmPortalReply::new(
                        VmPortalOutcome::Ok,
                        format!(
                            "The semantic UI selector became {} after {attempts} bounded inventory probe(s).",
                            condition.wire()
                        ),
                        json!({
                            "matched": true,
                            "condition": condition.wire(),
                            "selector": selector.json(),
                            "matches": matches,
                            "attempts": attempts,
                            "waited_ms": waited_millis(GUEST_UI_WAIT, started),
                            "inventory": ui_inventory_json(guest, &inventory)?,
                        }),
                    ));
                }
                last_matches = matches;
                last_inventory = Some(inventory);
                last_error = None;
            }
            Err(error) => {
                last_error = Some(bounded(&without_host_paths(&format!("{error:#}")), 512));
            }
        }
        if GUEST_UI_WAIT.expired(deadline) {
            let inventory = last_inventory
                .as_ref()
                .map(|inventory| ui_inventory_json(guest, inventory))
                .transpose()?;
            return Ok(VmPortalReply::new(
                VmPortalOutcome::TimedOut,
                format!(
                    "The semantic UI selector did not become {} within {timeout_ms} ms; bounded completeness evidence is included.",
                    condition.wire()
                ),
                json!({
                    "matched": false,
                    "condition": condition.wire(),
                    "selector": selector.json(),
                    "matches": last_matches,
                    "attempts": attempts,
                    "waited_ms": waited_millis(GUEST_UI_WAIT, started),
                    "inventory": inventory,
                    "last_error": last_error,
                }),
            ));
        }
        interruptible_input_wait(
            Duration::from_millis(poll_ms)
                .min(deadline.saturating_duration_since(GUEST_UI_WAIT.now())),
            Some(stop),
        )?;
    }
}

fn parse_ui_handle(
    authority: VmAuthority,
    session_id: &str,
    handle: &str,
) -> std::result::Result<String, String> {
    let fields = handle.split(':').collect::<Vec<_>>();
    if handle.len() > MAX_UI_HANDLE_BYTES
        || fields.len() != 5
        || fields[0] != "ui"
        || fields[4].len() != 64
        || !fields[4]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err("the UI handle is malformed; call inventory_ui again".to_owned());
    }
    if fields[1].parse::<u64>().ok() != Some(authority.epoch)
        || fields[2].parse::<u64>().ok() != Some(authority.incarnation)
        || fields[3] != session_id
    {
        return Err(
            "the UI handle belongs to another VM grant, guest incarnation, or SeedDesk session; call inventory_ui again"
                .to_owned(),
        );
    }
    Ok(fields[4].to_owned())
}

fn ui_handle_refusal(reason: impl Into<String>, handle: &str) -> VmPortalReply {
    VmPortalReply::new(
        VmPortalOutcome::Refused,
        reason,
        json!({"handle": handle, "input_sent": false}),
    )
}

fn point_selection_confirms_node(
    selection: &WidgetSelection,
    source: &UiInventorySource,
    node: &WidgetInventoryNode,
) -> bool {
    selection.inspection.application_id == source.application_id
        && selection.window == source.window
        && source.build_id.as_deref() == Some(selection.inspection.build_id.as_str())
        && selection
            .inspection
            .nodes
            .iter()
            // Confirm the exact provider-owned ancestor in case a hit landed on point-only detail
            // (icon, character, canvas); skip the picker UI's default depth while keeping the
            // action a real click at this region.
            .skip(if source.application_id == "seeddesk-desktop" {
                0
            } else {
                selection.inspection.desktop_ancestors
            })
            .any(|selected| {
                selected.role == node.role
                    && selected.label == node.label
                    && selected.interactive
                    && selected.sources == node.sources
                    && selected.region == node.region
            })
}

pub(in super::super) fn click_ui(
    guest: &mut Guest,
    handle: &str,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let inventory = read_ui_inventory(guest, stop)?;
    let revision = match parse_ui_handle(guest.authority, &inventory.session_id, handle) {
        Ok(revision) => revision,
        Err(reason) => return Ok(ui_handle_refusal(reason, handle)),
    };
    let mut found = Vec::new();
    for (source_index, source) in inventory.sources.iter().enumerate() {
        for node_index in 0..source.nodes.len() {
            if node_revision(source, &source.nodes, node_index)? == revision {
                found.push((source_index, node_index));
            }
        }
    }
    let [(source_index, node_index)] = found.as_slice() else {
        let reason = if found.is_empty() {
            "The UI handle is stale for the current semantic UI; call inventory_ui again."
        } else {
            "The UI handle no longer identifies one unambiguous semantic node; call inventory_ui again."
        };
        return Ok(ui_handle_refusal(reason, handle));
    };
    let source = &inventory.sources[*source_index];
    let node = &source.nodes[*node_index];
    if !node.interaction.interactive
        || !node.interaction.enabled
        || !node.interaction.supports_press
    {
        return Ok(ui_handle_refusal(
            "The provider does not currently declare this semantic node enabled and press-capable, so no input was sent.",
            handle,
        ));
    }
    let Some(span) =
        node.region.spans.iter().find(|span| {
            span.coverage > 0 && span.rectangle.width > 0 && span.rectangle.height > 0
        })
    else {
        return Ok(ui_handle_refusal(
            "The semantic node has no nonempty provider region, so no input was sent.",
            handle,
        ));
    };
    let scene_x = i64::from(span.rectangle.x) + i64::from(span.rectangle.width) / 2;
    let scene_y = i64::from(span.rectangle.y) + i64::from(span.rectangle.height) / 2;
    guest
        .refresh_pointer_topology()
        .context("confirm visible outputs before resolving the semantic UI handle")?;
    let target = match guest
        .pointer_topology
        .location_for_scene_point(scene_x, scene_y)
    {
        Ok(target) => target,
        Err(error) => {
            return Ok(ui_handle_refusal(
                format!(
                    "The semantic node is not on a currently visible output, so no input was sent: {}",
                    bounded(&without_host_paths(&format!("{error:#}")), 256)
                ),
                handle,
            ));
        }
    };
    let selection = match widget_selection_at(
        guest,
        target.output,
        target.x,
        target.y,
        WIDGET_PICK_TIMEOUT,
        stop,
    )? {
        Ok(selection) => selection,
        Err(mut refusal) => {
            refusal.data["handle"] = json!(handle);
            refusal.data["input_sent"] = json!(false);
            return Ok(refusal);
        }
    };
    if !point_selection_confirms_node(&selection, source, node) {
        return Ok(ui_handle_refusal(
            "The real point provider no longer confirms the same enabled semantic node at this handle's region, so the action click was not sent.",
            handle,
        ));
    }
    stop.ensure_running("between semantic confirmation and the action click")?;
    let action = click(
        guest,
        Some(target.output),
        Some(target.x),
        Some(target.y),
        VmPointerButton::Left,
        1,
        stop,
    )?;
    ensure!(
        action.outcome == VmPortalOutcome::Ok,
        "the confirmed semantic UI action click was not accepted"
    );
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "SeedDesk reconfirmed {:?} as an enabled {} and one real left click was injected.",
            node.label, node.role
        ),
        json!({
            "handle": handle,
            "handle_revision": revision,
            "application_id": source.application_id,
            "window": source.window,
            "node": node,
            "coordinate": {
                "output": target.output,
                "x": target.x,
                "y": target.y,
                "space": "output_snapshot",
            },
            "provider_reconfirmed": true,
            "confirming_click_consumed": true,
            "input_sent": true,
            "button": "left",
            "count": 1,
            "pointer": pointer_fields(guest),
        }),
    ))
}

pub(in super::super) fn latest_guest_wayland_socket(guest: &Guest) -> Result<String> {
    let journal = guest.checked_ssh(
        "sudo journalctl -b -t seeddesk --no-pager -o cat | \
         grep -F '\"event\":\"wayland_socket_exposed\"' | tail -n 1",
        GUEST_COMMAND_TIMEOUT,
        "find the guest desktop's Wayland socket",
    )?;
    for line in journal.lines().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(fields) = record.get("fields").and_then(Value::as_object) else {
            continue;
        };
        if fields.get("event").and_then(Value::as_str) != Some("wayland_socket_exposed") {
            continue;
        }
        let Some(path) = fields.get("path").and_then(Value::as_str) else {
            continue;
        };
        let path = Path::new(path);
        ensure!(
            path.is_absolute(),
            "the guest reported a relative Wayland socket"
        );
        ensure!(
            path.components().all(|component| {
                matches!(
                    component,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )
            }),
            "the guest reported a Wayland socket with traversal"
        );
        ensure!(
            path.starts_with("/run/") && path.file_name().is_some(),
            "the guest reported a Wayland socket outside its runtime area"
        );
        return Ok(path.to_string_lossy().into_owned());
    }
    bail!("the running guest desktop reported no Wayland socket")
}

pub(in super::super) fn clipboard_environment(guest: &Guest) -> Result<String> {
    let socket = latest_guest_wayland_socket(guest)?;
    let path = Path::new(&socket);
    let parent = path
        .parent()
        .context("the guest Wayland socket has no runtime directory")?;
    let name = path
        .file_name()
        .context("the guest Wayland socket has no name")?;
    Ok(format!(
        "env XDG_RUNTIME_DIR={} WAYLAND_DISPLAY={}",
        shell_quote(&parent.to_string_lossy()),
        shell_quote(&name.to_string_lossy())
    ))
}

/// Stops any lingering guest widget-picker process tree for one state directory.
///
/// The picker runs through `setsid sudo -n ... seeddesk-wayland-probe --widget-pick`
/// so SeedDesk accepts the administrator-owned pick without a guest Mutator window.
/// Because `sudo` (and an optional `use_pty` monitor) sits above the probe and both
/// run as root, unprivileged `kill` and `/proc/<pid>/exe` checks cannot stop them,
/// and killing only `sudo` with `SIGKILL` would orphan the probe. Running this under
/// `sudo -n python3` finds both the recorded wrapper tree and any orphaned probe
/// whose executable and `--state-directory` match, pins them with `pidfd_open`,
/// signals `SIGTERM`, and escalates the full surviving tree to `SIGKILL` if needed.
const STOP_WIDGET_PICK_SCRIPT: &str = r#"
import errno
import os
import select
import signal
import sys
import time

PROC_ROOT = "/proc"
GONE_ERRNOS = (errno.ESRCH, errno.EINVAL, errno.ENOENT)


def read_cmdline(pid):
    try:
        with open(f"{PROC_ROOT}/{pid}/cmdline", "rb") as stream:
            raw = stream.read()
    except OSError:
        return []
    if not raw:
        return []
    parts = raw.split(b"\0")
    if parts and parts[-1] == b"":
        parts.pop()
    return [part.decode("utf-8", "surrogateescape") for part in parts]


def read_ppid(pid):
    try:
        with open(f"{PROC_ROOT}/{pid}/status", "r", encoding="utf-8", errors="replace") as stream:
            for line in stream:
                if line.startswith("PPid:"):
                    return int(line.split()[1])
    except (OSError, ValueError, IndexError):
        return None
    return None


def ancestors(pid):
    seen = set()
    current = pid
    while current is not None and current > 0 and current not in seen:
        seen.add(current)
        if current == 1:
            break
        current = read_ppid(current)
    return seen


def all_pids():
    try:
        entries = os.listdir(PROC_ROOT)
    except OSError:
        return []
    return [int(entry) for entry in entries if entry.isdigit()]


def children_by_parent(pids):
    mapping = {}
    for pid in pids:
        parent = read_ppid(pid)
        if parent is not None:
            mapping.setdefault(parent, []).append(pid)
    return mapping


def subtree(root_pid, child_map):
    result = set()
    stack = [root_pid]
    while stack:
        current = stack.pop()
        if current in result:
            continue
        result.add(current)
        stack.extend(child_map.get(current, ()))
    return result


def matches_helper(pid, state, helper):
    try:
        if not os.path.samefile(f"{PROC_ROOT}/{pid}/exe", helper):
            return False
    except OSError:
        return False
    args = read_cmdline(pid)
    if len(args) < 4 or args[1] != "--widget-pick":
        return False
    for index in range(2, len(args) - 1):
        if args[index] == "--state-directory" and args[index + 1] == state:
            return True
    return False


def matches_wrapper(pid, state, helper):
    args = read_cmdline(pid)
    needle = [helper, "--widget-pick", "--state-directory", state]
    limit = len(args) - len(needle) + 1
    for index in range(max(0, limit)):
        if args[index : index + len(needle)] == needle:
            return True
    return False


def read_recorded_pid(state):
    try:
        with open(os.path.join(state, "pid"), "r", encoding="utf-8") as stream:
            text = stream.read().strip()
    except OSError:
        return None
    if not text or not text.isdigit():
        return None
    pid = int(text)
    return pid if pid > 1 else None


def collect_targets(state, helper, excluded):
    pids = [pid for pid in all_pids() if pid not in excluded]
    child_map = children_by_parent(pids)
    helpers = {pid for pid in pids if matches_helper(pid, state, helper)}
    targets = set()
    for helper_pid in helpers:
        targets.update(subtree(helper_pid, child_map))
    recorded = read_recorded_pid(state)
    if recorded is not None and recorded not in excluded:
        recorded_tree = subtree(recorded, child_map)
        if (
            recorded in helpers
            or matches_wrapper(recorded, state, helper)
            or bool(recorded_tree & helpers)
        ):
            targets.update(recorded_tree)
    targets.difference_update(excluded)
    return targets


def pin_pids(pids, pinned):
    for pid in pids:
        if pid in pinned:
            continue
        try:
            pinned[pid] = os.pidfd_open(pid)
        except OSError as error:
            if error.errno not in GONE_ERRNOS:
                raise


def send_signal(pinned, sig):
    for pid, fd in list(pinned.items()):
        try:
            signal.pidfd_send_signal(fd, sig)
        except OSError as error:
            if error.errno in GONE_ERRNOS:
                os.close(pinned.pop(pid))


def wait_exited(pinned, timeout_seconds):
    deadline = time.monotonic() + timeout_seconds
    while pinned:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        fd_to_pid = {fd: pid for pid, fd in pinned.items()}
        ready, _, _ = select.select(list(fd_to_pid), [], [], remaining)
        if not ready:
            break
        for fd in ready:
            pid = fd_to_pid[fd]
            os.close(pinned.pop(pid))


def main(state, helper):
    excluded = ancestors(os.getpid())
    pinned = {}
    try:
        targets = collect_targets(state, helper, excluded)
        if not targets:
            return
        pin_pids(targets, pinned)
        send_signal(pinned, signal.SIGTERM)
        wait_exited(pinned, 1.0)
        late = collect_targets(state, helper, excluded)
        if pinned or late:
            pin_pids(late, pinned)
            send_signal(pinned, signal.SIGKILL)
            wait_exited(pinned, 5.0)
    finally:
        for fd in pinned.values():
            try:
                os.close(fd)
            except OSError:
                pass


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
"#;

pub(in super::super) fn stop_widget_pick_command() -> String {
    format!(
        "state={GUEST_WIDGET_PICK_STATE}; sudo -n python3 -c {} \"$state\" {}",
        shell_quote(STOP_WIDGET_PICK_SCRIPT),
        shell_quote(WAYLAND_PROBE_PATH),
    )
}

fn widget_pick_timeout_seconds(remaining: Duration) -> u64 {
    remaining
        .as_secs()
        .saturating_add(u64::from(remaining.subsec_nanos() > 0))
        .max(1)
}

fn begin_widget_pick_command(environment: &str, timeout_seconds: u64) -> String {
    let stop_previous = stop_widget_pick_command();
    let timeout_seconds = timeout_seconds.max(1);
    format!(
        "{stop_previous} && \
         sudo -n rm -rf -- \"$state\" && install -d -m 0700 \"$state\" && {{ \
         umask 0022; \
         setsid sudo -n {environment} {WAYLAND_PROBE_PATH} --widget-pick \
           --state-directory \"$state\" --timeout-seconds {timeout_seconds} \
           </dev/null >\"$state/log\" 2>&1 & # atomic-write: exempt the helper's live log, tailed only for diagnostics\n\
         printf '%s\\n' $! >\"$state/pid\"; }}" // atomic-write: exempt read only by a later SSH command's stop, after this one returned
    )
}

fn widget_pick_marker_command(marker: &str) -> String {
    let quoted = shell_quote(marker);
    format!(
        "state={GUEST_WIDGET_PICK_STATE}; \
         if test -f \"$state\"/{quoted}; then exit 0; fi; \
         if test -f \"$state/finished\"; then exit 2; fi; \
         exit 1"
    )
}

fn widget_pick_running_command() -> String {
    format!(
        "state={GUEST_WIDGET_PICK_STATE}; \
         if test -f \"$state/cancelled\" || test -f \"$state/error\" || test -f \"$state/finished\"; then \
           if test -f \"$state/error\"; then head -c 512 \"$state/error\"; fi; \
           exit 1; \
         fi"
    )
}

fn ensure_widget_pick_running(guest: &Guest) -> Result<()> {
    let output = guest.ssh(&widget_pick_running_command(), Duration::from_secs(5))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    bail!(
        "the guest widget picker ended before confirmation{}",
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {}", bounded(&detail, 512))
        }
    )
}

pub(in super::super) fn wait_for_widget_pick_marker(
    guest: &Guest,
    marker: &str,
    deadline: Instant,
    stop: &VmRequestStop<'_>,
) -> Result<()> {
    let command = widget_pick_marker_command(marker);
    while !GUEST_WIDGET_PICK.expired(deadline) {
        stop.ensure_running("while the guest widget picker was active")?;
        if let Ok(output) = guest.ssh(&command, Duration::from_secs(5)) {
            if output.status.success() {
                return Ok(());
            }
            if output.status.code() == Some(2) {
                break;
            }
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the guest's widget picker is seen only by asking the guest over SSH
        // again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(50)));
    }
    let evidence = guest
        .ssh(
            &format!(
                "if test -f {GUEST_WIDGET_PICK_STATE}/cancelled; then \
                   printf 'cancelled: '; head -c 512 {GUEST_WIDGET_PICK_STATE}/cancelled; \
                 elif test -f {GUEST_WIDGET_PICK_STATE}/error; then \
                   printf 'error: '; head -c 512 {GUEST_WIDGET_PICK_STATE}/error; \
                 else tail -c 1024 {GUEST_WIDGET_PICK_STATE}/log 2>/dev/null || true; fi"
            ),
            Duration::from_secs(5),
        )
        .map_or_else(
            |_| String::new(),
            |output| String::from_utf8_lossy(&output.stdout).into_owned(),
        );
    bail!(
        "the guest widget picker did not reach {marker:?} in time{}",
        if evidence.trim().is_empty() {
            String::new()
        } else {
            format!(": {}", bounded(evidence.trim(), 512))
        }
    )
}

pub(in super::super) fn begin_widget_pick(
    guest: &Guest,
    deadline: Instant,
    stop: &VmRequestStop<'_>,
) -> Result<()> {
    let environment = clipboard_environment(guest)?;
    let timeout_seconds = widget_pick_timeout_seconds(GUEST_WIDGET_PICK.remaining(deadline));
    let command = begin_widget_pick_command(&environment, timeout_seconds);
    guest.checked_ssh(
        &command,
        GUEST_COMMAND_TIMEOUT,
        "start the guest widget picker",
    )?;
    wait_for_widget_pick_marker(guest, "ready", deadline, stop)
}

pub(in super::super) fn read_widget_pick_selection(guest: &Guest) -> Result<WidgetSelection> {
    let output = guest.ssh(
        &format!(
            "head -c {} {GUEST_WIDGET_PICK_STATE}/selection.json 2>/dev/null",
            MAX_WIDGET_INSPECTION_BYTES.saturating_add(1)
        ),
        GUEST_COMMAND_TIMEOUT,
    )?;
    let detail = if output.status.success() {
        String::new()
    } else {
        guest
            .ssh(
                &format!("head -c 512 {GUEST_WIDGET_PICK_STATE}/error 2>/dev/null || true"),
                Duration::from_secs(5),
            )
            .map_or_else(
                |_| String::new(),
                |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            )
    };
    ensure!(
        output.status.success(),
        "the guest widget picker returned no selection{}",
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {}", bounded(&detail, 512))
        }
    );
    ensure!(
        output.stdout.len() <= MAX_WIDGET_INSPECTION_BYTES,
        "the guest widget picker exceeded its result byte limit"
    );
    let selection: WidgetSelection =
        serde_json::from_slice(&output.stdout).context("decode the guest widget selection")?;
    validate_widget_selection(&selection).context("validate the guest widget selection")?;
    Ok(selection)
}

/// Run one provider-backed pick at an already-validated snapshot coordinate.
/// The nested result distinguishes an ordinary modal cancellation from a
/// controller or transport failure.
pub(in super::super) fn widget_selection_at(
    guest: &mut Guest,
    output: u32,
    x: u32,
    y: u32,
    timeout: Duration,
    stop: &VmRequestStop<'_>,
) -> Result<std::result::Result<WidgetSelection, VmPortalReply>> {
    let target = match guest.pointer_target(output, x, y)? {
        Ok(target) => target,
        Err(refusal) => return Ok(Err(refusal)),
    };
    guest.place_pointer(target)?;
    // The pointer enter and the picker request must reach the desktop in that
    // order. Starting the pick after placement also avoids a modal motion
    // roundtrip when the target was already under the pointer.
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt the guest desktop acknowledges no pointer enter, so the picker request
    // waits for the enter to have arrived first
    let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(60)));
    stop.ensure_running("before the guest widget picker started")?;
    let deadline = GUEST_WIDGET_PICK.deadline(timeout);
    let picked = (|| -> Result<_> {
        begin_widget_pick(guest, deadline, stop)?;
        // Wait 150ms for async app providers to populate widget tree before clicking.
        interruptible_input_wait(Duration::from_millis(150), Some(stop))?;
        ensure_widget_pick_running(guest)?;
        let click_reply = click(guest, None, None, None, VmPointerButton::Left, 1, stop)?;
        ensure!(
            click_reply.outcome == VmPortalOutcome::Ok,
            "the widget pick could not send its confirming click"
        );
        wait_for_widget_pick_marker(guest, "finished", deadline, stop)?;
        read_widget_pick_selection(guest)
    })();
    match picked {
        Ok(selection) => Ok(Ok(selection)),
        Err(error) => {
            let cancellation = guest
                .ssh(
                    &format!("head -c 512 {GUEST_WIDGET_PICK_STATE}/cancelled 2>/dev/null || true"),
                    Duration::from_secs(5),
                )
                .ok()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .filter(|reason| !reason.is_empty());
            let _ = guest.ssh(&stop_widget_pick_command(), Duration::from_secs(5));
            if let Some(reason) = cancellation {
                return Ok(Err(VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    format!(
                        "SeedDesk cancelled the semantic UI pick: {}",
                        bounded(&reason, 256)
                    ),
                    json!({
                        "output": output,
                        "x": x,
                        "y": y,
                        "coordinate_space": "output_snapshot",
                        "reason": bounded(&reason, 512),
                    }),
                )));
            }
            Err(error)
        }
    }
}

pub(in super::super) fn widget_selection_json(
    guest: &Guest,
    output: u32,
    x: u32,
    y: u32,
    selection: &WidgetSelection,
) -> Value {
    let application_provider_answered =
        selection.inspection.nodes.len() > selection.inspection.desktop_ancestors;
    json!({
        "coordinate": {
            "output": output,
            "x": x,
            "y": y,
            "space": "output_snapshot",
        },
        "pointer": pointer_fields(guest),
        "selected": selection.selected,
        "selected_node": selection.inspection.nodes.get(selection.selected),
        "selection": selection,
        "provider_backed": true,
        "application_provider_answered": application_provider_answered,
        "confirming_click_consumed": true,
    })
}

pub(in super::super) fn inspect_ui_at(
    guest: &mut Guest,
    output: u32,
    x: u32,
    y: u32,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    match widget_selection_at(guest, output, x, y, WIDGET_PICK_TIMEOUT, stop)? {
        Ok(selection) => Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            format!(
                "SeedDesk returned a validated {}-level widget hierarchy at output {output}, ({x}, {y}).",
                selection.inspection.nodes.len()
            ),
            widget_selection_json(guest, output, x, y, &selection),
        )),
        Err(refusal) => Ok(refusal),
    }
}

pub(in super::super) fn matching_widget_node(
    selection: &WidgetSelection,
    application_id: Option<&str>,
    role: Option<&str>,
    label: Option<&str>,
    interactive: Option<bool>,
) -> Option<usize> {
    if application_id
        .is_some_and(|application_id| selection.inspection.application_id != application_id)
    {
        return None;
    }
    selection.inspection.nodes.iter().position(|node| {
        role.is_none_or(|role| node.role == role)
            && label.is_none_or(|label| node.label == label)
            && interactive.is_none_or(|interactive| node.interactive == interactive)
    })
}

pub(in super::super) fn widget_absence_is_conclusive(selection: &WidgetSelection) -> bool {
    selection.inspection.application_id == "seeddesk-desktop"
        || selection.inspection.nodes.len() > selection.inspection.desktop_ancestors
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn wait_for_ui(
    guest: &mut Guest,
    output: u32,
    x: u32,
    y: u32,
    application_id: Option<&str>,
    role: Option<&str>,
    label: Option<&str>,
    interactive: Option<bool>,
    condition: VmUiCondition,
    timeout_ms: u64,
    poll_ms: u64,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    ensure!(
        application_id.is_some() || role.is_some() || label.is_some() || interactive.is_some(),
        "a semantic UI wait requires at least one node predicate"
    );
    let started = GUEST_UI_WAIT.now();
    let deadline = started + Duration::from_millis(timeout_ms);
    let mut attempts = 0_u32;
    let mut last_selection = None;
    let mut last_refusal: Option<Value> = None;
    let mut last_error: Option<String> = None;
    loop {
        stop.ensure_running("while waiting for semantic UI state")?;
        attempts = attempts.saturating_add(1);
        let remaining = deadline
            .saturating_duration_since(GUEST_UI_WAIT.now())
            .max(Duration::from_millis(1))
            .min(WIDGET_PICK_TIMEOUT);
        match widget_selection_at(guest, output, x, y, remaining, stop) {
            Ok(Ok(selection)) => {
                let matching_index =
                    matching_widget_node(&selection, application_id, role, label, interactive);
                let matched = match condition {
                    VmUiCondition::Present => matching_index.is_some(),
                    VmUiCondition::Absent => {
                        matching_index.is_none() && widget_absence_is_conclusive(&selection)
                    }
                };
                if matched {
                    let mut data = widget_selection_json(guest, output, x, y, &selection);
                    data["matched"] = json!(true);
                    data["condition"] = json!(condition.wire());
                    data["predicate"] = json!({
                        "application_id": application_id,
                        "role": role,
                        "label": label,
                        "interactive": interactive,
                    });
                    data["matching_node"] = matching_index
                        .and_then(|index| {
                            selection
                                .inspection
                                .nodes
                                .get(index)
                                .map(|node| (index, node))
                        })
                        .map_or(
                            Value::Null,
                            |(index, node)| json!({"index": index, "node": node}),
                        );
                    data["attempts"] = json!(attempts);
                    data["waited_ms"] = json!(waited_millis(GUEST_UI_WAIT, started));
                    return Ok(VmPortalReply::new(
                        VmPortalOutcome::Ok,
                        format!(
                            "The semantic UI predicate became {} after {} provider-backed probe(s).",
                            condition.wire(), attempts
                        ),
                        data,
                    ));
                }
                last_selection = Some(selection);
                last_refusal = None;
            }
            Ok(Err(refusal)) => {
                last_refusal = Some(refusal.data);
            }
            Err(error) if GUEST_UI_WAIT.expired(deadline) => {
                last_error = Some(bounded(&without_host_paths(&format!("{error:#}")), 512));
            }
            Err(error) => {
                return Err(error);
            }
        }
        if GUEST_UI_WAIT.expired(deadline) {
            let selection = last_selection
                .as_ref()
                .map(|selection| widget_selection_json(guest, output, x, y, selection));
            return Ok(VmPortalReply::new(
                VmPortalOutcome::TimedOut,
                format!(
                    "The semantic UI predicate did not become {} within {timeout_ms} ms; the last provider evidence is included.",
                    condition.wire()
                ),
                json!({
                    "matched": false,
                    "condition": condition.wire(),
                    "predicate": {
                        "application_id": application_id,
                        "role": role,
                        "label": label,
                        "interactive": interactive,
                    },
                    "attempts": attempts,
                    "waited_ms": waited_millis(GUEST_UI_WAIT, started),
                    "last_selection": selection,
                    "last_refusal": last_refusal,
                    "last_error": last_error,
                }),
            ));
        }
        interruptible_input_wait(
            Duration::from_millis(poll_ms)
                .min(deadline.saturating_duration_since(GUEST_UI_WAIT.now())),
            Some(stop),
        )?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use seeddesk_core::{
        desktop_protocol::SceneRect,
        widget_inspection::{
            WidgetInspection, WidgetInteractionState, WidgetNode, WidgetRegion, WidgetSelection,
            WidgetSource, WidgetSourcePurpose, WidgetSpan,
        },
    };

    fn inventory_node(parent: Option<usize>, label: &str, x: i32) -> WidgetInventoryNode {
        WidgetInventoryNode {
            control_id: None,
            value: None,
            parent,
            label: label.to_owned(),
            role: "button".to_owned(),
            interaction: WidgetInteractionState {
                interactive: true,
                enabled: true,
                supports_press: true,
                focused: Some(false),
                checked: None,
                selected: None,
                expanded: None,
            },
            sources: vec![WidgetSource {
                build_id: "app-build".to_owned(),
                file: "apps/example/src/view.rs".to_owned(),
                line: 10,
                column: 4,
                purpose: WidgetSourcePurpose::HitTest,
            }],
            region: WidgetRegion {
                spans: vec![WidgetSpan {
                    rectangle: SceneRect {
                        x,
                        y: 20,
                        width: 100,
                        height: 40,
                    },
                    coverage: u8::MAX,
                }],
            },
        }
    }

    fn inventory_source(
        application_id: &str,
        status: UiInventorySourceStatus,
        nodes: Vec<WidgetInventoryNode>,
    ) -> UiInventorySource {
        let provided = matches!(
            status,
            UiInventorySourceStatus::Complete | UiInventorySourceStatus::Truncated
        );
        UiInventorySource {
            authentication: None,
            application_id: application_id.to_owned(),
            window: (application_id != "seeddesk-desktop").then_some(7),
            status,
            build_id: provided.then(|| "app-build".to_owned()),
            nodes_total: provided.then_some(nodes.len()),
            nodes_complete: status == UiInventorySourceStatus::Complete,
            nodes,
        }
    }

    fn selector<'a>(
        application_id: Option<&'a str>,
        role: Option<&'a str>,
        label: Option<&'a str>,
    ) -> InventorySelector<'a> {
        InventorySelector {
            application_id,
            role,
            label,
            interactive: None,
            enabled: None,
            supports_press: None,
            focused: None,
            checked: None,
            selected: None,
            expanded: None,
        }
    }

    fn widget_selection() -> WidgetSelection {
        let node = |label: &str, role: &str, interactive: bool| WidgetNode {
            label: label.to_owned(),
            role: role.to_owned(),
            interactive,
            sources: vec![WidgetSource {
                build_id: "build".to_owned(),
                file: "src/view.rs".to_owned(),
                line: 1,
                column: 1,
                purpose: WidgetSourcePurpose::HitTest,
            }],
            region: WidgetRegion {
                spans: vec![WidgetSpan {
                    rectangle: SceneRect {
                        x: 0,
                        y: 0,
                        width: 100,
                        height: 100,
                    },
                    coverage: u8::MAX,
                }],
            },
        };
        WidgetSelection {
            inspection: WidgetInspection {
                application_id: "notepad".to_owned(),
                build_id: "build".to_owned(),
                desktop_ancestors: 1,
                nodes: vec![
                    node("Notepad", "window", false),
                    node("Save", "button", true),
                ],
            },
            window: Some(7),
            selected: 1,
        }
    }

    #[test]
    fn semantic_widget_predicates_match_validated_hierarchy_fields_exactly() {
        let selection = widget_selection();
        assert!(widget_absence_is_conclusive(&selection));
        assert_eq!(
            matching_widget_node(
                &selection,
                Some("notepad"),
                Some("button"),
                Some("Save"),
                Some(true),
            ),
            Some(1)
        );
        assert_eq!(
            matching_widget_node(&selection, None, Some("window"), None, Some(false)),
            Some(0)
        );
        assert_eq!(
            matching_widget_node(&selection, None, Some("button"), Some("save"), Some(true)),
            None,
            "labels are exact rather than fuzzy or pixel-derived"
        );

        let mut fallback = selection;
        fallback
            .inspection
            .nodes
            .truncate(fallback.inspection.desktop_ancestors);
        fallback.selected = fallback.inspection.nodes.len() - 1;
        assert!(
            !widget_absence_is_conclusive(&fallback),
            "an application window fallback cannot prove an application control is absent"
        );
        fallback.inspection.application_id = "seeddesk-desktop".to_owned();
        assert!(
            widget_absence_is_conclusive(&fallback),
            "generation-owned shell semantics are complete without an application provider"
        );
    }

    #[test]
    fn inventory_selectors_match_provider_facts_exactly() {
        let source = inventory_source(
            "example",
            UiInventorySourceStatus::Complete,
            vec![inventory_node(None, "Save", 10)],
        );
        let node = &source.nodes[0];
        assert!(inventory_node_matches(
            &source,
            node,
            selector(Some("example"), Some("button"), Some("Save"))
        ));
        assert!(!inventory_node_matches(
            &source,
            node,
            selector(Some("example"), Some("button"), Some("save"))
        ));
        let mut disabled = selector(Some("example"), Some("button"), Some("Save"));
        disabled.enabled = Some(false);
        assert!(!inventory_node_matches(&source, node, disabled));
    }

    #[test]
    fn inventory_absence_needs_complete_evidence_at_the_selected_scope() {
        let inventory = UiInventory {
            schema: 1,
            sequence: 1,
            session_id: "session".to_owned(),
            broker_build_id: "broker".to_owned(),
            desktop_build_id: "desktop".to_owned(),
            ui_revision: "revision".to_owned(),
            sources_total: 3,
            sources_complete: true,
            complete: false,
            sources: vec![
                inventory_source(
                    "seeddesk-desktop",
                    UiInventorySourceStatus::Complete,
                    vec![inventory_node(None, "Start", 0)],
                ),
                inventory_source(
                    "example",
                    UiInventorySourceStatus::Complete,
                    vec![inventory_node(None, "Save", 10)],
                ),
                inventory_source("legacy", UiInventorySourceStatus::Unsupported, Vec::new()),
            ],
        };
        assert!(!inventory_absence_is_conclusive(
            &inventory,
            selector(None, Some("button"), Some("Missing"))
        ));
        assert!(inventory_absence_is_conclusive(
            &inventory,
            selector(Some("example"), Some("button"), Some("Missing"))
        ));
        assert!(!inventory_absence_is_conclusive(
            &inventory,
            selector(Some("legacy"), Some("button"), Some("Missing"))
        ));
        assert!(inventory_absence_is_conclusive(
            &inventory,
            selector(Some("not-running"), Some("button"), Some("Missing"))
        ));
    }

    #[test]
    fn node_handles_track_only_the_relevant_lineage_and_distinguish_duplicates() {
        let mut source = inventory_source(
            "example",
            UiInventorySourceStatus::Complete,
            vec![
                inventory_node(None, "Window", 0),
                inventory_node(Some(0), "Save", 10),
            ],
        );
        let revision = node_revision(&source, &source.nodes, 1).unwrap();
        source.nodes.push(inventory_node(Some(0), "Unrelated", 200));
        assert_eq!(revision, node_revision(&source, &source.nodes, 1).unwrap());

        let mut changed = source.clone();
        changed.nodes[1].interaction.enabled = false;
        assert_ne!(
            revision,
            node_revision(&changed, &changed.nodes, 1).unwrap()
        );
        changed = source.clone();
        changed.nodes[1].region.spans[0].rectangle.x += 1;
        assert_ne!(
            revision,
            node_revision(&changed, &changed.nodes, 1).unwrap()
        );

        let duplicate = source.nodes[1].clone();
        source.nodes.push(duplicate);
        assert_ne!(
            node_revision(&source, &source.nodes, 1).unwrap(),
            node_revision(&source, &source.nodes, 3).unwrap(),
            "identical sibling controls still need distinct stable handles"
        );
    }

    #[test]
    fn ui_handles_are_fenced_by_grant_incarnation_and_broker_session() {
        let authority = VmAuthority {
            epoch: 12,
            incarnation: 34,
        };
        let revision = "a".repeat(64);
        let handle = format!("ui:12:34:session-a:{revision}");
        assert_eq!(
            parse_ui_handle(authority, "session-a", &handle),
            Ok(revision)
        );
        assert!(parse_ui_handle(
            VmAuthority {
                epoch: 13,
                incarnation: 34,
            },
            "session-a",
            &handle,
        )
        .unwrap_err()
        .contains("another VM grant"));
        assert!(parse_ui_handle(authority, "session-b", &handle).is_err());
        assert!(
            parse_ui_handle(authority, "session-a", "ui:12:34:session-a:not-a-digest")
                .unwrap_err()
                .contains("malformed")
        );
    }

    #[test]
    fn action_confirmation_requires_the_exact_canonical_provider_window() {
        let source = inventory_source(
            "example",
            UiInventorySourceStatus::Complete,
            vec![inventory_node(None, "Save", 10)],
        );
        let node = &source.nodes[0];
        let mut selection = WidgetSelection {
            inspection: WidgetInspection {
                application_id: source.application_id.clone(),
                build_id: source.build_id.clone().unwrap(),
                desktop_ancestors: 0,
                nodes: vec![WidgetNode {
                    label: node.label.clone(),
                    role: node.role.clone(),
                    interactive: true,
                    sources: node.sources.clone(),
                    region: node.region.clone(),
                }],
            },
            window: source.window,
            selected: 0,
        };
        assert!(point_selection_confirms_node(&selection, &source, node));
        let mut icon = selection.inspection.nodes[0].clone();
        icon.label = "Save icon".into();
        icon.role = "image".into();
        icon.interactive = false;
        selection.inspection.nodes.push(icon);
        selection.selected = 1;
        assert!(point_selection_confirms_node(&selection, &source, node));
        selection.inspection.nodes[0].sources[0].line += 1;
        assert!(!point_selection_confirms_node(&selection, &source, node));
        selection.inspection.nodes[0].sources[0].line -= 1;
        selection.inspection.desktop_ancestors = 1;
        assert!(!point_selection_confirms_node(&selection, &source, node));
        selection.inspection.desktop_ancestors = 0;
        selection.window = Some(8);
        assert!(!point_selection_confirms_node(&selection, &source, node));
        let mut shell = source.clone();
        shell.application_id = "seeddesk-desktop".into();
        shell.window = None;
        selection.window = None;
        selection.inspection.application_id = shell.application_id.clone();
        selection.inspection.desktop_ancestors = selection.inspection.nodes.len();
        assert!(point_selection_confirms_node(&selection, &shell, node));
    }

    struct ProcessTreeGuard {
        child: Option<std::process::Child>,
        descendant_pid: Option<libc::pid_t>,
    }

    impl ProcessTreeGuard {
        fn new(child: std::process::Child, descendant_pid: Option<libc::pid_t>) -> Self {
            Self {
                child: Some(child),
                descendant_pid,
            }
        }

        fn id(&self) -> u32 {
            self.child.as_ref().expect("child still owned").id()
        }

        fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            self.child.as_mut().expect("child still owned").try_wait()
        }

        fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            self.child.take().expect("child still owned").wait()
        }
    }

    impl Drop for ProcessTreeGuard {
        fn drop(&mut self) {
            if let Some(pid) = self.descendant_pid.take() {
                // SAFETY: `pid` was spawned by this test's wrapper process; sending
                // `SIGKILL` during teardown guarantees no test descendant leaks.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn spawn_fake_widget_pick_tree(
        helper: &Path,
        state: &Path,
        ignore_sigterm: bool,
    ) -> (ProcessTreeGuard, std::process::ChildStderr, libc::pid_t) {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        let wrapper_code = r#"
import signal, subprocess, sys
ignore = sys.argv[1] == "1"
if ignore:
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
child_code = (
    "import signal, sys\n"
    "if sys.argv[1] == '1':\n"
    "    signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
    "sys.stdout.write('ready\\n')\n"
    "sys.stdout.flush()\n"
    "while True:\n"
    "    signal.pause()\n"
)
child = subprocess.Popen(
    [sys.executable, "-c", child_code, sys.argv[1]],
    stdout=subprocess.PIPE,
    text=True,
)
assert child.stdout.readline().strip() == "ready"
sys.stdout.write(f"{child.pid}\n")
sys.stdout.flush()
while True:
    signal.pause()
"#;
        let mut child = Command::new("python3")
            .args(["-c", wrapper_code, if ignore_sigterm { "1" } else { "0" }])
            .arg(helper)
            .args(["--widget-pick", "--state-directory"])
            .arg(state)
            .args(["--timeout-seconds", "20"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fake widget-pick wrapper tree");
        let stdout = child.stdout.take().expect("wrapper stdout");
        let stderr = child.stderr.take().expect("wrapper stderr");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read descendant pid from fake wrapper");
        let descendant_pid = line
            .trim()
            .parse::<libc::pid_t>()
            .expect("parse descendant pid");
        (
            ProcessTreeGuard::new(child, Some(descendant_pid)),
            stderr,
            descendant_pid,
        )
    }

    fn pipe_closed_within(pipe: &std::process::ChildStderr, timeout_ms: i32) -> bool {
        use std::os::fd::AsRawFd;
        let mut pollfd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN | libc::POLLHUP,
            revents: 0,
        };
        // SAFETY: `pollfd` points to a single valid initialized `libc::pollfd`
        // referencing an open pipe descriptor owned by `pipe`.
        let ready = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
        ready == 1 && (pollfd.revents & libc::POLLHUP) != 0
    }

    #[test]
    fn widget_pick_timeout_rounds_up_and_never_drops_below_one_second() {
        assert_eq!(widget_pick_timeout_seconds(Duration::ZERO), 1);
        assert_eq!(widget_pick_timeout_seconds(Duration::from_nanos(1)), 1);
        assert_eq!(widget_pick_timeout_seconds(Duration::from_millis(999)), 1);
        assert_eq!(widget_pick_timeout_seconds(Duration::from_secs(1)), 1);
        assert_eq!(widget_pick_timeout_seconds(Duration::from_millis(1_001)), 2);
        assert_eq!(widget_pick_timeout_seconds(Duration::from_secs(20)), 20);
        assert_eq!(widget_pick_timeout_seconds(Duration::MAX), u64::MAX);
    }

    #[test]
    fn widget_pick_commands_run_probe_and_cleanup_as_root_with_valid_shell() {
        use std::process::Command;

        let environment = "env XDG_RUNTIME_DIR='/run/user/1000' WAYLAND_DISPLAY='wayland-0'";
        let begin = begin_widget_pick_command(environment, 17);
        let stop = stop_widget_pick_command();
        let marker = widget_pick_marker_command("ready");
        let running = widget_pick_running_command();

        assert!(
            stop.contains("sudo -n python3 -c "),
            "stopping root-owned picker processes must elevate with sudo -n: {stop}"
        );
        assert!(
            begin.contains("sudo -n rm -rf -- \"$state\" && install -d -m 0700 \"$state\""),
            "stale root-owned state must be removed before creating the private state dir: {begin}"
        );
        assert!(
            begin.contains("umask 0022;"),
            "root-written state files must stay readable inside the 0700 state dir: {begin}"
        );
        assert!(
            begin.contains(&format!(
                "setsid sudo -n {environment} {WAYLAND_PROBE_PATH} --widget-pick \
                 --state-directory \"$state\" --timeout-seconds 17 "
            )),
            "sudo -n must wrap env and pass the caller's --timeout-seconds: {begin}"
        );
        assert!(
            begin_widget_pick_command(environment, 0).contains("--timeout-seconds 1 "),
            "zero-second timeouts must clamp to at least one second"
        );
        assert!(marker.contains("if test -f \"$state/finished\"; then exit 2; fi"));
        assert!(running.contains("test -f \"$state/cancelled\""));
        assert!(running.contains("test -f \"$state/error\""));
        assert!(running.contains("test -f \"$state/finished\""));

        for (label, script) in [
            ("begin", begin.as_str()),
            ("stop", stop.as_str()),
            ("marker", marker.as_str()),
            ("running", running.as_str()),
        ] {
            let status = Command::new("sh")
                .args(["-n", "-c", script])
                .status()
                .expect("run POSIX shell syntax check");
            assert!(status.success(), "{label} command is not valid POSIX shell");
        }
        let parsed = Command::new("python3")
            .args([
                "-c",
                "import ast, sys; ast.parse(sys.argv[1])",
                STOP_WIDGET_PICK_SCRIPT,
            ])
            .status()
            .expect("parse STOP_WIDGET_PICK_SCRIPT with Python");
        assert!(parsed.success(), "STOP_WIDGET_PICK_SCRIPT must parse");
    }

    #[test]
    fn stop_widget_pick_terminates_wrapper_and_descendants_gracefully_and_on_sigkill() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::Command;

        let temporary = tempfile::tempdir().unwrap();
        let helper = temporary.path().join("seeddesk-wayland-probe");
        seeddesk_atomic_file::write(&helper, b"fake-helper").unwrap();

        for ignore_sigterm in [false, true] {
            let state = temporary.path().join(if ignore_sigterm {
                "state-sigkill"
            } else {
                "state-sigterm"
            });
            std::fs::create_dir_all(&state).unwrap();
            let (mut tree, stderr, _descendant_pid) =
                spawn_fake_widget_pick_tree(&helper, &state, ignore_sigterm);
            seeddesk_atomic_file::write(state.join("pid"), format!("{}\n", tree.id())).unwrap();

            let status = Command::new("python3")
                .args(["-c", STOP_WIDGET_PICK_SCRIPT])
                .arg(&state)
                .arg(&helper)
                .status()
                .expect("run STOP_WIDGET_PICK_SCRIPT");
            assert!(status.success());

            let exited = tree.wait().expect("reap fake wrapper");
            assert!(
                !exited.success(),
                "fake wrapper should have been terminated by signal"
            );
            if ignore_sigterm {
                assert_eq!(
                    exited.signal(),
                    Some(libc::SIGKILL),
                    "a SIGTERM-ignoring wrapper must escalate to SIGKILL"
                );
            }
            assert!(
                pipe_closed_within(&stderr, 5_000),
                "descendant must also terminate instead of being orphaned when the wrapper exits"
            );
        }
    }

    #[test]
    fn stop_widget_pick_leaves_unrelated_and_other_state_processes_untouched() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        let temporary = tempfile::tempdir().unwrap();
        let helper = temporary.path().join("seeddesk-wayland-probe");
        seeddesk_atomic_file::write(&helper, b"fake-helper").unwrap();
        let state = temporary.path().join("state-target");
        let other_state = temporary.path().join("state-other");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&other_state).unwrap();

        // Unrelated process whose PID stands in `$state/pid` (simulating PID reuse).
        let mut unrelated_child = Command::new("python3")
            .args([
                "-c",
                "import signal, sys; sys.stdout.write('ready\\n'); sys.stdout.flush(); signal.pause()",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn unrelated process");
        let mut line = String::new();
        BufReader::new(unrelated_child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "ready");
        let mut unrelated = ProcessTreeGuard::new(unrelated_child, None);

        // Active picker wrapper for a different state directory.
        let (mut other_tree, _other_stderr, _other_descendant) =
            spawn_fake_widget_pick_tree(&helper, &other_state, false);

        seeddesk_atomic_file::write(state.join("pid"), format!("{}\n", unrelated.id())).unwrap();

        let status = Command::new("python3")
            .args(["-c", STOP_WIDGET_PICK_SCRIPT])
            .arg(&state)
            .arg(&helper)
            .status()
            .expect("run STOP_WIDGET_PICK_SCRIPT");
        assert!(status.success());

        assert!(
            unrelated.try_wait().unwrap().is_none(),
            "an unrelated process that reused the recorded PID must not be signalled"
        );
        assert!(
            other_tree.try_wait().unwrap().is_none(),
            "a picker running for another state directory must not be signalled"
        );

        // Missing or malformed pid files exit cleanly without error.
        for bad_pid in ["", "not-a-pid\n", "999999999\n"] {
            seeddesk_atomic_file::write(state.join("pid"), bad_pid).unwrap();
            let status = Command::new("python3")
                .args(["-c", STOP_WIDGET_PICK_SCRIPT])
                .arg(&state)
                .arg(&helper)
                .status()
                .unwrap();
            assert!(status.success(), "bad pid {bad_pid:?} must exit cleanly");
        }
        std::fs::remove_file(state.join("pid")).unwrap();
        let status = Command::new("python3")
            .args(["-c", STOP_WIDGET_PICK_SCRIPT])
            .arg(temporary.path().join("nonexistent-state"))
            .arg(&helper)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn stop_widget_pick_identifies_orphaned_helper_by_executable_and_state_directory() {
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let temporary = tempfile::tempdir().unwrap();
        let helper = temporary.path().join("seeddesk-wayland-probe");
        let other_binary = temporary.path().join("other-binary");
        seeddesk_atomic_file::write(&helper, b"helper").unwrap();
        seeddesk_atomic_file::write(&other_binary, b"other").unwrap();

        let state = temporary.path().join("state-target");
        let other_state = temporary.path().join("state-other");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&other_state).unwrap();

        let proc_root = temporary.path().join("proc");
        let add_proc = |pid: u32, ppid: u32, exe: &Path, args: &[&str]| {
            let dir = proc_root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            symlink(exe, dir.join("exe")).unwrap();
            let mut cmdline = Vec::new();
            for arg in args {
                cmdline.extend_from_slice(arg.as_bytes());
                cmdline.push(0);
            }
            seeddesk_atomic_file::write(dir.join("cmdline"), cmdline).unwrap();
            seeddesk_atomic_file::write(
                dir.join("status"),
                format!("Name:\tproc\nPPid:\t{ppid}\n"),
            )
            .unwrap();
        };

        let helper_str = helper.to_str().unwrap();
        let state_str = state.to_str().unwrap();
        let other_state_str = other_state.to_str().unwrap();

        // 100: orphaned helper matching executable, mode, and state directory.
        add_proc(
            100,
            1,
            &helper,
            &[
                helper_str,
                "--widget-pick",
                "--state-directory",
                state_str,
                "--timeout-seconds",
                "20",
            ],
        );
        // 101: helper running for a different state directory -> ignored.
        add_proc(
            101,
            1,
            &helper,
            &[
                helper_str,
                "--widget-pick",
                "--state-directory",
                other_state_str,
            ],
        );
        // 102: helper running a different probe mode -> ignored.
        add_proc(
            102,
            1,
            &helper,
            &[
                helper_str,
                "--output-layout",
                "--state-directory",
                state_str,
            ],
        );
        // 103: different binary pretending to pass the same flags -> ignored.
        add_proc(
            103,
            1,
            &other_binary,
            &[helper_str, "--widget-pick", "--state-directory", state_str],
        );
        // 200 -> 201 -> 202: recorded wrapper/monitor whose argv does not spell the
        // helper directly, with a descendant matching helper -> whole tree selected.
        add_proc(200, 1, &other_binary, &["sudo-monitor"]);
        add_proc(201, 200, &other_binary, &["pty-relay"]);
        add_proc(
            202,
            201,
            &helper,
            &[helper_str, "--widget-pick", "--state-directory", state_str],
        );
        // 300: matching helper that is in the excluded ancestor set -> ignored.
        add_proc(
            300,
            1,
            &helper,
            &[helper_str, "--widget-pick", "--state-directory", state_str],
        );
        seeddesk_atomic_file::write(state.join("pid"), "200\n").unwrap();

        let inspect = r#"
import json, sys
namespace = {"__name__": "test_stop_widget_pick"}
exec(compile(sys.argv[1], "stop_widget_pick", "exec"), namespace)
namespace["PROC_ROOT"] = sys.argv[2]
targets = sorted(namespace["collect_targets"](sys.argv[3], sys.argv[4], {300}))
print(json.dumps(targets))
"#;
        let output = Command::new("python3")
            .args([
                "-c",
                inspect,
                STOP_WIDGET_PICK_SCRIPT,
                proc_root.to_str().unwrap(),
                state_str,
                helper_str,
            ])
            .output()
            .expect("evaluate collect_targets against synthetic /proc");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let targets: Vec<u32> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(targets, vec![100, 200, 201, 202]);
    }
}
