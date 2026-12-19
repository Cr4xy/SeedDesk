use super::*;

/// Max solid spans per cursor, bounding per-frame element count while leaving headroom for
/// anti-aliased silhouettes at the largest supported display scale.
pub const MAX_CURSOR_SPANS: usize = 8192;
/// Maximum size, and maximum hotspot offset, of one cursor span in logical
/// pixels.
pub const MAX_CURSOR_EXTENT: i32 = 256;
/// Selects cursor drawing source across the broker/generation boundary: generation owns policy
/// while broker owns the live Wayland surface so wl_pointer.set_cursor renders without exposing app
/// identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorPresentation {
    /// Draw the generation's hotspot-relative spans.
    #[default]
    Generation,
    /// Draw the current pointer client's live cursor surface, falling back to
    /// the generation's spans until that surface has drawable content.
    ClientSurface,
}
/// Hotspot-relative span in SCENE_UNITS_PER_PIXEL with premultiplied rgba.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorSpan {
    pub dx: i32,
    pub dy: i32,
    pub width: i32,
    pub height: i32,
    pub rgba: [u8; 4],
}

/// Client cursor request using wp_cursor_shape_v1 (CSS) names plus Default (also for unset),
/// Hidden, and ClientSurface. Pixels/handles stay in the broker; generation decides policy and
/// rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerCursor {
    /// The desktop's own pointer, which is also what nothing-asked means.
    #[default]
    Default,
    Hidden,
    /// The current pointer client supplied a `wl_surface` rather than naming a
    /// standard shape. [`CursorPresentation::ClientSurface`] presents it.
    ClientSurface,
    ContextMenu,
    Help,
    /// The hand a link is followed with. Named `pointer` by CSS and by the
    /// extension, which is why the ordinary arrow above is `default`.
    Pointer,
    Progress,
    Wait,
    Cell,
    Crosshair,
    Text,
    VerticalText,
    Alias,
    Copy,
    Move,
    NoDrop,
    NotAllowed,
    Grab,
    Grabbing,
    EResize,
    NResize,
    NeResize,
    NwResize,
    SResize,
    SeResize,
    SwResize,
    WResize,
    EwResize,
    NsResize,
    NeswResize,
    NwseResize,
    ColResize,
    RowResize,
    AllScroll,
    ZoomIn,
    ZoomOut,
    DndAsk,
    AllResize,
}

impl PointerCursor {
    /// All PointerCursor variants for test enumeration; must stay in sync with the enum (generation
    /// code enforces completeness via exhaustive match).
    pub const EVERY: &'static [Self] = &[
        Self::Default,
        Self::Hidden,
        Self::ClientSurface,
        Self::ContextMenu,
        Self::Help,
        Self::Pointer,
        Self::Progress,
        Self::Wait,
        Self::Cell,
        Self::Crosshair,
        Self::Text,
        Self::VerticalText,
        Self::Alias,
        Self::Copy,
        Self::Move,
        Self::NoDrop,
        Self::NotAllowed,
        Self::Grab,
        Self::Grabbing,
        Self::EResize,
        Self::NResize,
        Self::NeResize,
        Self::NwResize,
        Self::SResize,
        Self::SeResize,
        Self::SwResize,
        Self::WResize,
        Self::EwResize,
        Self::NsResize,
        Self::NeswResize,
        Self::NwseResize,
        Self::ColResize,
        Self::RowResize,
        Self::AllScroll,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::DndAsk,
        Self::AllResize,
    ];
}

/// Plain opaque wedge scanned out only before the generation reports its first appearance; actual
/// cursor shape and anti-aliasing belong to generation policy.
const FALLBACK_CURSOR_ROW_WIDTHS: &[i32] = &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 7, 5, 4, 3, 2, 2];
const FALLBACK_CURSOR_RGBA: [u8; 4] = [242, 242, 242, 255];

impl Default for DesktopAppearance {
    fn default() -> Self {
        Self {
            gpu_scene: GpuScene::default(),
            output_colors: Vec::new(),
            background_rgba: [31, 31, 31, 255],
            lock_screen: false,
            credential_prompt: false,
            x_settings: BTreeMap::new(),
            x_resources: BTreeMap::new(),
            cursor: FALLBACK_CURSOR_ROW_WIDTHS
                .iter()
                .copied()
                .enumerate()
                .map(|(row, width)| CursorSpan {
                    dx: 0,
                    dy: i32::try_from(row).expect("fallback cursor row fits i32")
                        * SCENE_UNITS_PER_PIXEL,
                    width: width * SCENE_UNITS_PER_PIXEL,
                    height: SCENE_UNITS_PER_PIXEL,
                    rgba: FALLBACK_CURSOR_RGBA,
                })
                .collect(),
            cursor_swing: None,
            cursor_sleep: None,
            cursor_dizzy: None,
            cursor_comet: None,
            cursor_companion: None,
            foreground: Vec::new(),
            decorative_overlay: DecorativeOverlay::default(),
            window_overlays: Vec::new(),
            cursor_presentation: CursorPresentation::Generation,
            scene_plane: ScenePlane::Chrome,
            held_desktop_frame: None,
            zoom_percent: None,
            zoom_anchor: None,
            unmagnified: UnmagnifiedArt::default(),
            observe_target_geometry: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;
    #[test]
    fn pointer_cursor_ownership_forwarding_and_distinct_wire_names() {
        let before = state();
        let mut after = before.clone();
        after.pointer_cursor = PointerCursor::Text;
        assert!(
            format!("{:#}", validate_migration(&before, &after).unwrap_err()).contains("asked for")
        );

        let mut held = before;
        held.pointer_cursor = PointerCursor::Pointer;
        assert_eq!(held.for_generation().pointer_cursor, PointerCursor::Pointer);

        let mut names = std::collections::HashSet::new();
        for cursor in PointerCursor::EVERY {
            assert!(names.insert(serde_json::to_string(cursor).unwrap()));
        }
        assert_eq!(names.len(), PointerCursor::EVERY.len());
    }
}
