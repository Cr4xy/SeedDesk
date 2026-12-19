use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopAppearance {
    #[serde(default, skip_serializing_if = "GpuScene::is_empty")]
    pub gpu_scene: GpuScene,
    /// Per-output color transforms applied to the final monitor output (including cursor and
    /// exclusive scenes, never public captures); omitted outputs use identity.
    /// Validated and GPU-prepared before adoption; not hardware-application confirmation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_colors: Vec<OutputColorDeclaration>,
    pub background_rgba: [u8; 4],
    /// Bounded generation policy published through each broker-owned private
    /// X server. Values never affect the server's coordinate-space scale.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub x_settings: BTreeMap<String, DesktopXSetting>,
    /// Published to `RESOURCE_MANAGER` on each private X server for Xlib, Xcursor, and
    /// non-XSETTINGS toolkits; never affects the server's coordinate scale.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub x_resources: BTreeMap<String, DesktopXResource>,
    /// Pointer cursor as hotspot-relative solid spans with premultiplied color, drawn topmost so
    /// generations compose arbitrary shapes/outlines without broker-side cursor themes.
    pub cursor: Vec<CursorSpan>,
    /// How the cursor's drawing swings about its hotspot, played by the
    /// broker at every refresh ([`CursorSwing`]); none stands still.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_swing: Option<CursorSwing>,
    /// How the pointer falls asleep when it is left alone, played by the
    /// broker on its own idle clock ([`CursorSleep`]); none stays awake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_sleep: Option<CursorSleep>,
    /// A dizzy spell, its stars circling the pointer's tip, played by the
    /// broker from when it first adopts the spell ([`CursorDizzy`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_dizzy: Option<CursorDizzy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_comet: Option<CursorComet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_companion: Option<CursorCompanion>,
    /// Noninteractive generation art above client popups and below the human
    /// cursor. This bounded plane supports additional cursors and annotations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreground: Vec<SolidSceneElement>,
    /// Noninteractive decorative overlay art above the shell scene on visible
    /// frames only (omitted from captures, exclusive/credential planes, and
    /// masked immediately when an external Asset Repository theme meets
    /// private input). Kept separate from `scene` so high-frequency front
    /// decorations never shift shell box/raster indices or invalidate retained
    /// chrome layers.
    #[serde(default, skip_serializing_if = "DecorativeOverlay::is_empty")]
    pub decorative_overlay: DecorativeOverlay,
    /// Generation-owned application UI, separately drawable and addressable
    /// through the canonical parent window's input capability. Consent and
    /// global desktop controls must never be registered here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub window_overlays: Vec<WindowOverlay>,
    /// Selects broker spans vs client cursor surface; spans always remain the fallback if a client
    /// cursor has no buffer, is destroyed, or fails import, and generations cannot pick another
    /// client's surface.
    pub cursor_presentation: CursorPresentation,
    pub scene_plane: ScenePlane,
    /// Lock-screen state: updates logind's locked hint, retires pending unlock requests when
    /// cleared, and is rejected unless `scene_plane` is `Exclusive`.
    pub lock_screen: bool,
    /// The desktop's administrator password prompt holds the keyboard. Nothing
    /// is measured while it or the lock screen stands.
    #[serde(default)]
    pub credential_prompt: bool,
    /// A broker-composed still of every connected display, retained while this
    /// value is present. Naming a new frame captures the desktop as it stood
    /// immediately before the state first named it, without the pointer; the
    /// generation scene and pointer remain live above it. `presented=false`
    /// retains those pixels while putting the live desktop back underneath,
    /// so a tool may move between still-image and live-video work without
    /// losing the instant it originally held.
    ///
    /// The renderer and client surfaces remain broker-owned. This declaration
    /// is only the generic policy boundary that says when their composed
    /// pixels are retained and whether that retained frame is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_desktop_frame: Option<HeldDesktopFrame>,
    /// Magnifies only the pointer's display around the pointer (other displays unzoomed), keeping
    /// input in unscaled desktop coordinates; clamped to `[100, MAX_ZOOM_PERCENT]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom_percent: Option<u32>,
    /// Actual source rectangle to center on its containing output instead of
    /// the pointer. The generation clips to exactly one visible output; none
    /// retains pointer behavior. Input coordinates are unaffected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom_anchor: Option<Rect>,
    /// Noninteractive art drawn at unscaled desktop coordinates above everything (including
    /// pointer) on magnified displays only; excluded from screenshots, recordings, and shared
    /// streams.
    #[serde(default, skip_serializing_if = "UnmagnifiedArt::is_empty")]
    pub unmagnified: UnmagnifiedArt,
    /// Observe only the current client's target geometry. The broker owns
    /// its live surface and translates owner-local rectangles; the generation
    /// decides when this observation is needed and what to follow.
    #[serde(default)]
    pub observe_target_geometry: bool,
}

/// The most solid elements [`DecorativeOverlay`] may carry across all displays.
pub const MAX_DECORATIVE_OVERLAY_SOLIDS: usize = 16_384;

/// The most placed shaped boxes [`DecorativeOverlay`] may carry across all displays.
pub const MAX_DECORATIVE_OVERLAY_BOXES: usize = 128;

/// Noninteractive front decorative art drawn above the shell scene on visible
/// frames only, in front-to-back order like the scene lists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecorativeOverlay {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elements: Vec<SolidSceneElement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boxes: Vec<SceneBox>,
}

impl DecorativeOverlay {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty() && self.boxes.is_empty()
    }
}

/// The most solid elements [`UnmagnifiedArt`] may carry across all displays.
pub const MAX_UNMAGNIFIED_SOLIDS: usize = 1024;

/// Generation art drawn unmagnified in front of a magnified display, in
/// front-to-back order like the scene lists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnmagnifiedArt {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elements: Vec<SolidSceneElement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rasters: Vec<RasterSceneElement>,
}

impl UnmagnifiedArt {
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty() && self.rasters.is_empty()
    }
}

pub const MAX_ZOOM_PERCENT: u32 = 1600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum DesktopXSetting {
    Integer(i32),
    String(String),
    /// A logical value resolved against the immutable scale of that X server.
    DeviceScaledInteger(i32),
    Color([u16; 4]),
}

/// X resource values are declarative data, written as text into the
/// resource database. There is no colour kind: a resource names a colour as
/// text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum DesktopXResource {
    Integer(i32),
    String(String),
    /// A logical value resolved against the immutable scale of that X server.
    DeviceScaledInteger(i32),
}

pub(in crate::desktop_protocol) fn validate_x_resources(
    resources: &BTreeMap<String, DesktopXResource>,
) -> Result<()> {
    if resources.len() > 64 {
        bail!("desktop X resources exceed 64 entries");
    }
    for (name, value) in resources {
        // RESOURCE_MANAGER entries are `name:\tvalue`; colons or newlines would split declarations.
        if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-*?".contains(&b))
        {
            bail!("desktop X resource has an invalid name");
        }
        match value {
            DesktopXResource::String(value)
                if value.len() > 4096 || value.chars().any(char::is_control) =>
            {
                bail!("desktop X resource string exceeds its bounded text contract");
            }
            DesktopXResource::DeviceScaledInteger(value) if !(0..=1_000_000).contains(value) => {
                bail!("desktop X resource cannot be safely scaled");
            }
            _ => {}
        }
    }
    Ok(())
}

pub(in crate::desktop_protocol) fn validate_x_settings(
    settings: &BTreeMap<String, DesktopXSetting>,
) -> Result<()> {
    if settings.len() > 64 {
        bail!("desktop X settings exceed 64 entries");
    }
    for (name, value) in settings {
        if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b))
            || name == "Gdk/WindowScalingFactor"
        {
            bail!("desktop X setting has an invalid or coordinate-scale name");
        }
        match value {
            DesktopXSetting::String(value)
                if value.len() > 4096 || value.chars().any(char::is_control) =>
            {
                bail!("desktop X setting string exceeds its bounded text contract");
            }
            DesktopXSetting::DeviceScaledInteger(value) if !(0..=1_000_000).contains(value) => {
                bail!("desktop X setting cannot be safely scaled");
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowOverlay {
    pub id: u64,
    pub parent: u64,
    pub rectangle: Rect,
    pub keyboard: bool,
    pub scene: Vec<SolidSceneElement>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowOverlayInput {
    Pointer {
        position: Point,
        button: Option<(u32, DesktopPointerButtonState)>,
    },
    Scroll {
        vertical: f64,
    },
    Key {
        key: KeyPress,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldDesktopFrame {
    /// A nonzero generation-owned identity. A standing frame keeps this
    /// identity while `presented` changes; replacing it requires releasing it
    /// first, so one identity can never silently come to mean new pixels.
    pub frame: u64,
    /// Whether the retained pixels replace the live client and desktop planes
    /// underneath the generation's scene right now.
    pub presented: bool,
}
/// Ordered ladder coupling shell z-order and pointer routing in one enum so generations cannot
/// declare conflicting draw-order and input-grab combinations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenePlane {
    /// Drawn below client inlays and the frontmost window's popups (so tray icons/menus sit on
    /// top); pointer-opaque spans still block clicks from reaching windows behind.
    #[default]
    Chrome,
    /// Drawn above all client surfaces; pointer-opaque spans withhold
    /// focus/enter/motion/buttons/axes from clients underneath, while uncovered points pass
    /// through.
    Modal,
    /// Drawn above all clients; pointer-opaque spans intercept buttons and axes while passing
    /// pointer focus/motion so inspection tools can hover widgets safely.
    /// Never used for the on-screen keyboard.
    Inspection,
    /// Drawn above all clients and blocks all pointer focus, motion, buttons, axes, and gestures
    /// everywhere regardless of opaque spans (required for lock screens).
    /// An already-pressed client button keeps its seat click-grab motion and matching release until
    /// let go.
    Exclusive,
}

impl ScenePlane {
    /// Whether this plane draws over client inlays and the frontmost window's
    /// popups instead of under them.
    #[must_use]
    pub const fn above_clients(self) -> bool {
        matches!(self, Self::Modal | Self::Inspection | Self::Exclusive)
    }

    /// Whether a pointer-opaque span on this plane denies the surface
    /// underneath pointer focus, and with it enter, motion, and hover.
    #[must_use]
    pub const fn claims_pointer_focus(self) -> bool {
        matches!(self, Self::Chrome | Self::Modal | Self::Exclusive)
    }

    /// Whether this plane is drawn over client inlays while client windows are
    /// still drawn, so the bar must leave its inlay slots open for the icons
    /// to show through.
    #[must_use]
    pub const fn cuts_inlay_slots(self) -> bool {
        matches!(self, Self::Modal | Self::Inspection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;
    #[test]
    fn appearance_x_settings_x_resources_overlays_and_held_frames() {
        let before = state();
        let mut xs = before.clone();
        xs.appearance.x_settings = BTreeMap::from([
            (
                "Toolkit/Font".into(),
                DesktopXSetting::String("Example Serif 10".into()),
            ),
            (
                "Toolkit/DPI".into(),
                DesktopXSetting::DeviceScaledInteger(120 * 1024),
            ),
            (
                "Toolkit/Accent".into(),
                DesktopXSetting::Color([1, 2, 3, 65535]),
            ),
        ]);
        validate_migration(&before, &xs).unwrap();
        assert_eq!(
            serde_json::from_slice::<DesktopAppearance>(
                &serde_json::to_vec(&xs.appearance).unwrap()
            )
            .unwrap(),
            xs.appearance
        );
        for (name, value) in [
            ("Gdk/WindowScalingFactor", DesktopXSetting::Integer(2)),
            ("bad\nname", DesktopXSetting::Integer(1)),
            (
                "Toolkit/DPI",
                DesktopXSetting::DeviceScaledInteger(i32::MAX),
            ),
            ("Toolkit/Font", DesktopXSetting::String("x".repeat(4097))),
            ("Toolkit/Font", DesktopXSetting::String("bad\0font".into())),
        ] {
            let mut bad = xs.clone();
            bad.appearance.x_settings.insert(name.into(), value);
            assert!(validate_migration(&before, &bad).is_err());
        }

        let mut xr = before.clone();
        xr.appearance.x_resources = BTreeMap::from([
            (
                "Xcursor.size".into(),
                DesktopXResource::DeviceScaledInteger(24),
            ),
            (
                "Toolkit*font".into(),
                DesktopXResource::String("Example Serif 10".into()),
            ),
        ]);
        validate_migration(&before, &xr).unwrap();
        assert_eq!(
            serde_json::from_slice::<DesktopAppearance>(
                &serde_json::to_vec(&xr.appearance).unwrap()
            )
            .unwrap(),
            xr.appearance
        );
        for (name, value) in [
            ("bad:name", DesktopXResource::Integer(1)),
            ("bad\nname", DesktopXResource::Integer(1)),
            ("", DesktopXResource::Integer(1)),
            (
                "Xcursor.size",
                DesktopXResource::DeviceScaledInteger(i32::MAX),
            ),
            ("Toolkit.font", DesktopXResource::String("x".repeat(4097))),
            (
                "Toolkit.font",
                DesktopXResource::String("two\nlines".into()),
            ),
        ] {
            let mut bad = xr.clone();
            bad.appearance.x_resources.insert(name.into(), value);
            assert!(validate_migration(&before, &bad).is_err());
        }

        let rect = Rect {
            x: 40,
            y: 40,
            width: 300,
            height: 180,
        };
        let mut ov = before.clone();
        ov.appearance.window_overlays.push(WindowOverlay {
            id: 72,
            parent: 9,
            rectangle: rect,
            keyboard: true,
            scene: vec![SolidSceneElement {
                rectangle: SceneRect::from_logical(rect),
                rgba: [30, 40, 50, 255],
                pointer_opaque: true,
            }],
        });
        validate_migration(&before, &ov).unwrap();
        let mut bad = ov.clone();
        bad.appearance.window_overlays[0].parent = 99;
        assert!(validate_migration(&ov, &bad).is_err());
        bad = ov.clone();
        bad.appearance.window_overlays[0].scene[0].rectangle.width += SCENE_UNITS_PER_PIXEL;
        assert!(validate_migration(&ov, &bad).is_err());
        bad = ov.clone();
        bad.appearance.foreground = bad.appearance.window_overlays[0].scene.clone();
        assert!(validate_migration(&ov, &bad).is_err());
        bad.appearance.foreground[0].pointer_opaque = false;
        validate_migration(&ov, &bad).unwrap();

        let mut held = before.clone();
        held.appearance.held_desktop_frame = Some(HeldDesktopFrame {
            frame: 41,
            presented: true,
        });
        validate_migration(&before, &held).unwrap();
        let mut live = held.clone();
        live.appearance.held_desktop_frame = Some(HeldDesktopFrame {
            frame: 41,
            presented: false,
        });
        validate_migration(&held, &live).unwrap();
        let mut replaced = live.clone();
        replaced.appearance.held_desktop_frame = Some(HeldDesktopFrame {
            frame: 42,
            presented: true,
        });
        assert!(validate_migration(&live, &replaced).is_err());
        let mut released = live.clone();
        released.appearance.held_desktop_frame = None;
        validate_migration(&live, &released).unwrap();
        let mut exclusive = held.clone();
        exclusive.appearance.scene_plane = ScenePlane::Exclusive;
        assert!(validate_migration(&held, &exclusive).is_err());
        let mut zero = before.clone();
        zero.appearance.held_desktop_frame = Some(HeldDesktopFrame {
            frame: 0,
            presented: true,
        });
        assert!(validate_migration(&before, &zero).is_err());
    }
}
