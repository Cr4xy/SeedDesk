//! Third-party desktop tools: the standard protocols that let a program the
//! person runs list and manage windows, draw a panel or overlay, or copy the
//! screen — what bars, docks, launchers, `slurp`, `grim` and `wf-recorder`
//! are built on.
//!
//! The broker owns every protocol object and the facts here; whether a
//! launch may use a tool, where a panel stands and which one holds the
//! keyboard are generation policy. A launch the desktop started with
//! `desktop_tools` uses all of them without asking. Any other launch asks once
//! per tool through a [`DesktopToolRequest`], which the generation answers
//! with [`DesktopAction::AnswerDesktopTool`]; an allowed tool stays allowed
//! until that launch ends. Stopping a screen copier withdraws screen copy
//! from its whole launch, `desktop_tools` or not: the launch asks again the
//! next time it copies. A connection no launch accounts for never gets one.
use super::*;

/// The most questions one desktop holds at once. A program asks once per
/// tool and launch, so this bounds a misbehaving swarm, not ordinary use.
pub const MAX_DESKTOP_TOOL_REQUESTS: usize = 64;
pub const MAX_SCREEN_COPIERS: usize = 64;
pub const MAX_LAYER_SURFACES: usize = 256;
/// The longest panel namespace carried; longer ones are shortened by the broker.
pub const MAX_LAYER_NAMESPACE_BYTES: usize = 128;
pub const MAX_DESKTOP_TOOL_APPLICATION_ID_BYTES: usize = 256;

/// One family of standard protocols a launch is allowed or refused as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopTool {
    /// Wayland ext_foreign_toplevel_list_v1 and zwlr_foreign_toplevel_manager_v1.
    WindowList,
    /// Wayland zwlr_layer_shell_v1.
    Overlay,
    /// Wayland ext_image_copy_capture_manager_v1 and zwlr_screencopy_manager_v1.
    ScreenCopy,
}

/// The launch a tool belongs to, as the broker authenticated it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopToolOwner {
    pub application_id: String,
    pub instance: DesktopApplicationInstance,
    /// The launch's [`DesktopAction::LaunchApplication`] `launch_context`,
    /// carried back unchanged so the generation can tell which of its own
    /// launches asks or copies; zero when it asked for no correlation.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub launch_context: u64,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopToolRequest {
    pub id: u64,
    pub tool: DesktopTool,
    pub owner: DesktopToolOwner,
}

/// One connection that has copied the screen and is still connected: what a
/// sharing indicator shows, and what [`DesktopAction::StopScreenCopy`] ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenCopier {
    pub id: u64,
    pub owner: DesktopToolOwner,
}

/// The broker's account of tool questions and screen copying. A generation
/// reads it and answers through actions; it may not edit it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopToolState {
    /// Unanswered questions, oldest first.
    pub requests: Vec<DesktopToolRequest>,
    /// Connections copying the screen, oldest first.
    pub copiers: Vec<ScreenCopier>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerLevel {
    /// Under every window, over the desktop's own art: wallpapers.
    Background,
    Bottom,
    /// Over the windows, under the desktop's own bar and menus: bars and docks.
    Top,
    /// Over the windows and the desktop's bar, under its prompts and lock
    /// screen: launchers, notifications, region pickers.
    Overlay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerKeyboard {
    #[default]
    None,
    /// Whenever it is shown: a launcher being typed into.
    Exclusive,
    /// When the person points at it and presses.
    OnDemand,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerAnchor {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerMargin {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

/// A zwlr_layer_shell_v1 surface: all fields except placement are broker-owned client requests,
/// while placement is the generation's sole response (used to configure client size and clip its
/// content).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopLayerSurface {
    pub id: u64,
    pub owner: DesktopToolOwner,
    pub namespace: String,
    /// The connector name of the display the client asked for, or `None`
    /// when it left the choice to the desktop.
    #[serde(deserialize_with = "Option::deserialize")]
    pub display: Option<String>,
    pub level: LayerLevel,
    pub anchor: LayerAnchor,
    pub margin: LayerMargin,
    /// Space along its anchored edge the panel asks other things to keep
    /// clear of; zero asks nothing, a negative value asks to cover even
    /// space other panels reserved.
    pub exclusive_zone: i32,
    /// The size the client asked for in logical pixels; zero in a direction
    /// asks to be stretched between the two anchored edges.
    pub width: u32,
    pub height: u32,
    pub keyboard: LayerKeyboard,
    /// Whether the client has drawn into it since it was last configured.
    pub mapped: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub placement: Option<Rect>,
}

fn validate_owner(owner: &DesktopToolOwner) -> Result<()> {
    if owner.application_id.is_empty()
        || owner.application_id.len() > MAX_DESKTOP_TOOL_APPLICATION_ID_BYTES
    {
        bail!("a desktop tool owner must name a bounded application");
    }
    Ok(())
}

pub fn validate_desktop_tools(tools: &DesktopToolState) -> Result<()> {
    if tools.requests.len() > MAX_DESKTOP_TOOL_REQUESTS {
        bail!("too many desktop tool requests");
    }
    if tools.copiers.len() > MAX_SCREEN_COPIERS {
        bail!("too many screen copiers");
    }
    let mut requests = BTreeSet::new();
    let mut asked = BTreeSet::new();
    for request in &tools.requests {
        validate_owner(&request.owner)?;
        if request.id == 0 || !requests.insert(request.id) {
            bail!("invalid desktop tool request identity");
        }
        if !asked.insert((request.owner.instance, request.tool)) {
            bail!("a launch asks for each desktop tool once");
        }
    }
    let mut copiers = BTreeSet::new();
    for copier in &tools.copiers {
        validate_owner(&copier.owner)?;
        if copier.id == 0 || !copiers.insert(copier.id) {
            bail!("invalid screen copier identity");
        }
    }
    Ok(())
}

/// Checks one state's panels on their own: bounded, unique and with sane
/// requests. Placement is checked against the outputs by
/// [`validate_layer_surface_migration`].
pub fn validate_layer_surfaces(state: &DesktopState) -> Result<()> {
    if state.layer_surfaces.len() > MAX_LAYER_SURFACES {
        bail!("too many layer surfaces");
    }
    let mut ids = BTreeSet::new();
    for surface in &state.layer_surfaces {
        validate_owner(&surface.owner)?;
        if surface.id == 0 || !ids.insert(surface.id) {
            bail!("invalid layer surface identity");
        }
        if surface.namespace.len() > MAX_LAYER_NAMESPACE_BYTES {
            bail!("layer surface {} has an unbounded namespace", surface.id);
        }
    }
    if let Some(focused) = state.focused_layer_surface {
        let Some(surface) = state
            .layer_surfaces
            .iter()
            .find(|surface| surface.id == focused)
        else {
            bail!("the focused layer surface {focused} is not one of the desktop's panels");
        };
        if surface.keyboard == LayerKeyboard::None || !surface.mapped || surface.placement.is_none()
        {
            bail!("layer surface {focused} cannot hold the keyboard while it asks for none or is not shown");
        }
    }
    Ok(())
}

/// Checks the generation's answer about panels: the list belongs to the
/// broker, and only where each one goes, and which one holds the keyboard, is
/// the generation's to state.
pub(super) fn validate_layer_surface_migration(
    before: &DesktopState,
    after: &DesktopState,
) -> Result<()> {
    validate_layer_surfaces(after)?;
    if before.layer_surfaces.len() != after.layer_surfaces.len() {
        bail!(
            "desktop migration returned {} layer surfaces against the {} it was given; a \
             generation may not invent or drop a client's panel",
            after.layer_surfaces.len(),
            before.layer_surfaces.len()
        );
    }
    for (prior, current) in before.layer_surfaces.iter().zip(&after.layer_surfaces) {
        let unplaced = |surface: &DesktopLayerSurface| DesktopLayerSurface {
            placement: None,
            ..surface.clone()
        };
        if unplaced(prior) != unplaced(current) {
            bail!(
                "desktop migration changed broker-owned facts of layer surface {}",
                prior.id
            );
        }
        let Some(placement) = current.placement else {
            continue;
        };
        let fits = placement.width > 0
            && placement.height > 0
            && placement
                .x
                .checked_add(placement.width)
                .zip(placement.y.checked_add(placement.height))
                .is_some_and(|(right, bottom)| {
                    after.outputs.iter().any(|output| {
                        placement.x >= output.x
                            && placement.y >= output.y
                            && right <= output.right()
                            && bottom <= output.bottom()
                    })
                });
        if !fits {
            bail!(
                "desktop migration placed layer surface {} at {placement:?}, which is not a \
                 positive box inside one of {:?}",
                current.id,
                after.outputs
            );
        }
    }
    // A panel holding the keyboard over the lock screen would be typed into
    // instead of the passphrase field.
    if after.focused_layer_surface.is_some()
        && (before.power.lock_required || after.appearance.scene_plane == ScenePlane::Exclusive)
    {
        bail!("no panel holds the keyboard while the session is protected or a prompt stands");
    }
    if before.desktop_tools != after.desktop_tools {
        bail!("a desktop generation may not edit broker-owned desktop tool facts");
    }
    validate_desktop_tools(&after.desktop_tools)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;

    fn owner() -> DesktopToolOwner {
        DesktopToolOwner {
            application_id: "desktop-entry".into(),
            instance: DesktopApplicationInstance::Launch { serial: 3 },
            launch_context: 0,
        }
    }

    fn with_panel() -> DesktopState {
        let mut state = state();
        state.layer_surfaces.push(DesktopLayerSurface {
            id: 4,
            owner: owner(),
            namespace: "bar".into(),
            display: None,
            level: LayerLevel::Top,
            anchor: LayerAnchor {
                top: true,
                left: true,
                right: true,
                bottom: false,
            },
            margin: LayerMargin::default(),
            exclusive_zone: 30,
            width: 0,
            height: 30,
            keyboard: LayerKeyboard::OnDemand,
            mapped: true,
            placement: None,
        });
        state
    }

    #[test]
    fn a_generation_places_panels_and_nothing_else_about_them() {
        let before = with_panel();
        let output = before.outputs[0];
        let mut placed = before.clone();
        placed.layer_surfaces[0].placement = Some(Rect {
            height: 30,
            ..output
        });
        placed.focused_layer_surface = Some(4);
        assert!(validate_layer_surface_migration(&before, &placed).is_ok());

        let mut outside = before.clone();
        outside.layer_surfaces[0].placement = Some(Rect {
            x: output.right(),
            ..output
        });
        assert!(validate_layer_surface_migration(&before, &outside).is_err());

        let mut renamed = before.clone();
        renamed.layer_surfaces[0].namespace = "other".into();
        assert!(validate_layer_surface_migration(&before, &renamed).is_err());

        let mut dropped = before.clone();
        dropped.layer_surfaces.clear();
        assert!(validate_layer_surface_migration(&before, &dropped).is_err());

        // An unplaced panel cannot hold the keyboard.
        let mut unplaced = before.clone();
        unplaced.focused_layer_surface = Some(4);
        assert!(validate_layer_surface_migration(&before, &unplaced).is_err());
    }

    #[test]
    fn tool_questions_and_copiers_are_the_broker_s_alone() {
        let mut before = state();
        before.desktop_tools.requests.push(DesktopToolRequest {
            id: 1,
            tool: DesktopTool::ScreenCopy,
            owner: owner(),
        });
        let mut answered = before.clone();
        answered.desktop_tools.requests.clear();
        assert!(validate_layer_surface_migration(&before, &answered).is_err());

        let mut twice = before.clone();
        twice.desktop_tools.requests.push(DesktopToolRequest {
            id: 2,
            tool: DesktopTool::ScreenCopy,
            owner: owner(),
        });
        assert!(validate_desktop_tools(&twice.desktop_tools).is_err());
        assert!(validate_desktop_tools(&before.desktop_tools).is_ok());
    }
}
