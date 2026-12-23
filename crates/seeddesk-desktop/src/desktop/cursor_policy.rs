use super::*;
use seeddesk_core::desktop_protocol::{MAX_CURSOR_EXTENT, MAX_CURSOR_SPANS};
use seeddesk_ui::appearance::theme::icons::{
    compose_move_pieces, CursorLineStyle, CursorPack, CursorPiece, CursorRole, Pointer,
};
use std::sync::{LazyLock, Mutex};

/// Two-color contrast invariant: the outline separates the fill from dark backgrounds and the fill
/// separates the outline from light ones.
pub(super) fn cursor_fill_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.pointer_fill)
}
pub(super) fn cursor_outline_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.pointer_outline)
}
/// Default outline width in cursor pixels (themes override via icons.pointer.outline /
/// cursor_outline); strokes the whole polygon, rounding the tip and tail corners.
#[cfg(test)]
pub(super) const CURSOR_OUTLINE: f32 = 1.25;

/// How far the outline reaches out of the pointer's drawing under the current
/// theme, in cursor pixels. Under High Contrast, preserves at least the standard
/// outline width so the two-color contrast invariant stays visible even if a
/// theme configures a thinner outline.
pub(super) fn cursor_outline() -> f32 {
    let outline = seeddesk_ui::appearance::theme::with(|theme| theme.icons.pointer.outline);
    if seeddesk_ui::appearance::high_contrast() {
        outline.max(Pointer::ORIGINAL.outline)
    } else {
        outline
    }
}

/// Bounded process-wide registry mapping [`CursorPack::content_hash()`] to its
/// [`CursorPack`], allowing `Copy` [`PointerLook`] cache keys to resolve custom
/// packs even outside the active thread-local theme snapshot.
const MAX_CURSOR_PACK_CACHE: usize = 32;

struct CachedCursorPack {
    hash: u64,
    pack: Arc<CursorPack>,
}

static CURSOR_PACK_CACHE: LazyLock<Mutex<Vec<CachedCursorPack>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

struct CachedThemeShapes {
    /// Holds the exact immutable `Arc<Theme>` whose `PointerShapes` (and `CursorPack`
    /// content hash) was computed, avoiding rehashing on every `PointerLook::current()`
    /// while preventing pointer-reuse ABA collisions.
    theme: Arc<seeddesk_ui::appearance::theme::Theme>,
    shapes: PointerShapes,
}

thread_local! {
    static CACHED_THEME_SHAPES: RefCell<Option<CachedThemeShapes>> = const { RefCell::new(None) };
}

fn register_cursor_pack(hash: u64, pack: &CursorPack) {
    let mut cache = CURSOR_PACK_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(pos) = cache.iter().position(|entry| entry.hash == hash) {
        let entry = cache.remove(pos);
        cache.push(entry);
        return;
    }
    if cache.len() >= MAX_CURSOR_PACK_CACHE {
        cache.remove(0);
    }
    cache.push(CachedCursorPack {
        hash,
        pack: Arc::new(pack.clone()),
    });
}

fn lookup_cursor_pack(hash: u64) -> Option<Arc<CursorPack>> {
    let cache = CURSOR_PACK_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache
        .iter()
        .rev()
        .find(|entry| entry.hash == hash)
        .map(|entry| Arc::clone(&entry.pack))
}

/// Snapshots the active theme's declarative [`CursorPack`], if any, so background
/// workers (such as Xcursor generation) evaluate the exact pack captured beside
/// [`PointerLook::current()`] without touching thread-local theme state.
pub(super) fn current_cursor_pack() -> Option<Arc<CursorPack>> {
    let theme = seeddesk_ui::appearance::theme::current();
    theme.icons.pointer.pack.as_ref().map(|pack| {
        let _ = PointerShapes::current();
        Arc::new(pack.clone())
    })
}

/// Pointer drawing sets: the theme's `icons.pointer.pack` when it has one, the standard set
/// otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum PointerShapes {
    #[default]
    Standard,
    /// A declarative [`CursorPack`] identified by its deterministic 64-bit
    /// content hash (`CursorPack::content_hash()`).
    Pack(u64),
}

impl PointerShapes {
    #[cfg(test)]
    pub(super) fn from_pack(pack: &CursorPack) -> Self {
        let hash = pack.content_hash();
        register_cursor_pack(hash, pack);
        Self::Pack(hash)
    }

    pub(super) const fn pack_hash(self) -> Option<u64> {
        match self {
            Self::Pack(hash) => Some(hash),
            Self::Standard => None,
        }
    }

    pub(super) fn current() -> Self {
        let theme = seeddesk_ui::appearance::theme::current();
        CACHED_THEME_SHAPES.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(cached) = slot.as_ref().filter(|c| Arc::ptr_eq(&c.theme, &theme)) {
                return cached.shapes;
            }
            let shapes = if let Some(pack) = theme.icons.pointer.pack.as_ref() {
                let hash = pack.content_hash();
                register_cursor_pack(hash, pack);
                Self::Pack(hash)
            } else {
                Self::Standard
            };
            *slot = Some(CachedThemeShapes { theme, shapes });
            shapes
        })
    }
}

/// Everything a theme says about how the pointer is drawn: its two colours,
/// how wide its outline is and which drawings it is made of (including any
/// declarative [`CursorPack`] content hash). Every sampled cursor is kept under
/// it, and the X cursor theme is drawn in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PointerLook {
    pub(super) colours: PointerColours,
    /// The outline's width, kept as its bits so the look can be a key.
    outline: u32,
    pub(super) shapes: PointerShapes,
}

impl PointerLook {
    pub(super) fn current() -> Self {
        Self {
            colours: pointer_colours(),
            outline: cursor_outline().to_bits(),
            shapes: PointerShapes::current(),
        }
    }

    #[cfg(test)]
    pub(super) fn new(colours: PointerColours, outline: f32, shapes: PointerShapes) -> Self {
        Self {
            colours,
            outline: outline.to_bits(),
            shapes,
        }
    }

    #[cfg(test)]
    pub(super) fn with_pack(colours: PointerColours, outline: f32, pack: &CursorPack) -> Self {
        Self {
            colours,
            outline: outline.to_bits(),
            shapes: PointerShapes::from_pack(pack),
        }
    }

    pub(super) fn with_standard_shapes(self) -> Self {
        Self {
            shapes: PointerShapes::Standard,
            ..self
        }
    }

    pub(super) fn outline(self) -> f32 {
        f32::from_bits(self.outline)
    }

    #[cfg(test)]
    pub(super) const fn pack_hash(self) -> Option<u64> {
        self.shapes.pack_hash()
    }
}

/// Matches the broker migration limits (`MAX_CURSOR_SPANS` and `MAX_CURSOR_EXTENT`) so a custom
/// [`CursorPack`] that overflows span count or span extent at extreme display/cursor/shake scale
/// falls back cleanly to standard ink instead of failing the generation.
pub(super) fn cursor_spans_valid_for_broker(spans: &[CursorSpan]) -> bool {
    let extent = MAX_CURSOR_EXTENT * SCENE_UNITS_PER_PIXEL;
    !spans.is_empty()
        && spans.len() <= MAX_CURSOR_SPANS
        && spans.iter().all(|span| {
            span.rgba[3] > 0
                && span.rgba[..3]
                    .iter()
                    .all(|&channel| channel <= span.rgba[3])
                && (1..=extent).contains(&span.width)
                && (1..=extent).contains(&span.height)
                && (-extent..=extent).contains(&span.dx)
                && (-extent..=extent).contains(&span.dy)
        })
}

/// Closed arrow fill polygon in cursor pixels (tip hotspot at (0, 0), +y down). Kept continuous
/// rather than a row table so sampling gives the broker smooth edge coverage instead of a
/// staircase.
pub(super) const CURSOR_POLYGON: &[(f32, f32)] = &[
    (0.0, 0.0),
    (12.6, 12.6),
    (7.6, 13.4),
    (11.4, 21.8),
    (8.2, 23.3),
    (4.4, 15.0),
    (0.0, 19.0),
];

/// Badge offset (cursor pixels from tip) and scale; positioned clear of the arrow's outline so
/// pointer and action/drop badge read as two distinct things.
pub(super) const CURSOR_BADGE_AT: (f32, f32) = (18.5, 18.5);
pub(super) const CURSOR_BADGE_SIZE: f32 = 0.9;
/// The two badges drawn from a figure that also stands on its own, sized so
/// that each lands in the same room beside the arrow as every other badge.
pub(super) const CURSOR_HOURGLASS_BADGE_SIZE: f32 = 0.62;
pub(super) const CURSOR_NO_ENTRY_BADGE_SIZE: f32 = 0.62;

pub(super) const CURSOR_QUARTER_TURN: f32 = std::f32::consts::FRAC_PI_2;
pub(super) const CURSOR_EIGHTH_TURN: f32 = std::f32::consts::FRAC_PI_4;

/// Double-headed arrow silhouette shared with the shell's own resize affordance (ARROW_HEAD_LENGTH,
/// ARROW_SHAFT_HALF_THICKNESS, ARROW_HALF_LENGTH) so client and window-edge resize cursors match.
pub(super) const CURSOR_DOUBLE_ARROW_POLYGON: &[(f32, f32)] = &[
    (-ARROW_HALF_LENGTH, 0.0),
    (
        ARROW_HEAD_LENGTH - ARROW_HALF_LENGTH,
        -ARROW_HEAD_HALF_WIDTH,
    ),
    (
        ARROW_HEAD_LENGTH - ARROW_HALF_LENGTH,
        -ARROW_SHAFT_HALF_THICKNESS,
    ),
    (
        ARROW_HALF_LENGTH - ARROW_HEAD_LENGTH,
        -ARROW_SHAFT_HALF_THICKNESS,
    ),
    (
        ARROW_HALF_LENGTH - ARROW_HEAD_LENGTH,
        -ARROW_HEAD_HALF_WIDTH,
    ),
    (ARROW_HALF_LENGTH, 0.0),
    (ARROW_HALF_LENGTH - ARROW_HEAD_LENGTH, ARROW_HEAD_HALF_WIDTH),
    (
        ARROW_HALF_LENGTH - ARROW_HEAD_LENGTH,
        ARROW_SHAFT_HALF_THICKNESS,
    ),
    (
        ARROW_HEAD_LENGTH - ARROW_HALF_LENGTH,
        ARROW_SHAFT_HALF_THICKNESS,
    ),
    (ARROW_HEAD_LENGTH - ARROW_HALF_LENGTH, ARROW_HEAD_HALF_WIDTH),
];

/// Cursor ink in cursor pixels around hotspot, styled server-side by name so client cursors match
/// the desktop. Intentionally aliases all 14 resize names to 4 turns, move/all-scroll/all-resize to
/// one 4-way arrow, and dnd-ask to help.
pub(super) fn cursor_ink(cursor: PointerCursor) -> Vec<CursorInk> {
    cursor_ink_in(cursor, PointerShapes::current())
}

pub(super) fn cursor_ink_in(cursor: PointerCursor, shapes: PointerShapes) -> Vec<CursorInk> {
    cursor_ink_with_pack(cursor, shapes, None)
}

pub(super) fn cursor_ink_with_pack(
    cursor: PointerCursor,
    shapes: PointerShapes,
    explicit_pack: Option<&CursorPack>,
) -> Vec<CursorInk> {
    match shapes {
        PointerShapes::Standard => standard_cursor_ink(cursor),
        PointerShapes::Pack(hash) => {
            if let Some(pack) = explicit_pack.filter(|pack| pack.content_hash() == hash) {
                return cursor_ink_for_pack(cursor, pack);
            }
            if let Some(ink) = CACHED_THEME_SHAPES.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .filter(|cached| cached.shapes == PointerShapes::Pack(hash))
                    .and_then(|cached| cached.theme.icons.pointer.pack.as_ref())
                    .map(|pack| cursor_ink_for_pack(cursor, pack))
            }) {
                return ink;
            }
            if let Some(pack) = lookup_cursor_pack(hash) {
                return cursor_ink_for_pack(cursor, &pack);
            }
            standard_cursor_ink(cursor)
        }
    }
}

pub(super) fn cursor_ink_for_pack(cursor: PointerCursor, pack: &CursorPack) -> Vec<CursorInk> {
    match cursor {
        PointerCursor::Default | PointerCursor::Hidden | PointerCursor::ClientSurface => {
            apply_line_style(pack_arrow_raw_ink(pack), pack.line_style)
        }
        PointerCursor::Pointer => pack_role_or(pack, CursorRole::Pointer, pointing_hand_ink),
        PointerCursor::Grab => pack_role_or(pack, CursorRole::Grab, open_hand_ink),
        PointerCursor::Grabbing => pack_role_or(pack, CursorRole::Grabbing, closed_hand_ink),
        PointerCursor::Text => pack_role_or(pack, CursorRole::Text, text_beam_ink),
        PointerCursor::VerticalText => {
            if let Some(custom) = role_raw_ink(pack, CursorRole::VerticalText) {
                apply_line_style(custom, pack.line_style)
            } else {
                let base = role_raw_ink(pack, CursorRole::Text).unwrap_or_else(text_beam_ink);
                apply_line_style(
                    placed_ink(&base, 1.0, CURSOR_QUARTER_TURN, (0.0, 0.0)),
                    pack.line_style,
                )
            }
        }
        PointerCursor::Crosshair => pack_role_or(pack, CursorRole::Crosshair, crosshair_ink),
        PointerCursor::Cell => pack_role_or(pack, CursorRole::Cell, cell_ink),
        PointerCursor::EResize
        | PointerCursor::WResize
        | PointerCursor::EwResize
        | PointerCursor::ColResize => pack_resize_ink(pack, CursorRole::ResizeHorizontal, 0.0),
        PointerCursor::NResize
        | PointerCursor::SResize
        | PointerCursor::NsResize
        | PointerCursor::RowResize => {
            pack_resize_ink(pack, CursorRole::ResizeVertical, CURSOR_QUARTER_TURN)
        }
        PointerCursor::NwResize | PointerCursor::SeResize | PointerCursor::NwseResize => {
            pack_resize_ink(pack, CursorRole::ResizeNwse, CURSOR_EIGHTH_TURN)
        }
        PointerCursor::NeResize | PointerCursor::SwResize | PointerCursor::NeswResize => {
            pack_resize_ink(pack, CursorRole::ResizeNesw, -CURSOR_EIGHTH_TURN)
        }
        PointerCursor::Move | PointerCursor::AllScroll | PointerCursor::AllResize => {
            pack_move_ink(pack)
        }
        PointerCursor::Wait => pack_role_or(pack, CursorRole::Wait, hourglass_ink),
        PointerCursor::Progress => pack_badged_ink(
            pack,
            CursorRole::Progress,
            &hourglass_ink(),
            CURSOR_HOURGLASS_BADGE_SIZE,
        ),
        PointerCursor::Help | PointerCursor::DndAsk => pack_badged_ink(
            pack,
            CursorRole::Help,
            &question_mark_ink(),
            CURSOR_BADGE_SIZE,
        ),
        PointerCursor::Copy => {
            pack_badged_ink(pack, CursorRole::Copy, &plus_ink(), CURSOR_BADGE_SIZE)
        }
        PointerCursor::Alias => {
            pack_badged_ink(pack, CursorRole::Alias, &shortcut_ink(), CURSOR_BADGE_SIZE)
        }
        PointerCursor::ContextMenu => pack_badged_ink(
            pack,
            CursorRole::ContextMenu,
            &menu_ink(),
            CURSOR_BADGE_SIZE,
        ),
        PointerCursor::NoDrop => pack_badged_ink(
            pack,
            CursorRole::NoDrop,
            &no_entry_ink(),
            CURSOR_NO_ENTRY_BADGE_SIZE,
        ),
        PointerCursor::NotAllowed => pack_role_or(pack, CursorRole::NotAllowed, no_entry_ink),
        PointerCursor::ZoomIn => pack_role_or(pack, CursorRole::ZoomIn, || magnifier_ink(true)),
        PointerCursor::ZoomOut => pack_role_or(pack, CursorRole::ZoomOut, || magnifier_ink(false)),
    }
}

fn role_raw_ink(pack: &CursorPack, role: CursorRole) -> Option<Vec<CursorInk>> {
    let drawing = pack.roles.get(&role)?;
    let pieces = drawing.expand().ok()?;
    if pieces.is_empty() {
        return None;
    }
    Some(
        pieces
            .into_iter()
            .map(|piece| CursorInk {
                shape: piece.shape,
                cut: piece.cut,
            })
            .collect(),
    )
}

fn apply_line_style(ink: Vec<CursorInk>, style: CursorLineStyle) -> Vec<CursorInk> {
    let Some(pen) = style.pen() else {
        return ink;
    };
    ink.into_iter()
        .flat_map(|piece| {
            let cut = piece.cut;
            seeddesk_ui::appearance::icon_set::ink::penned(piece.shape, pen, 1.0)
                .into_iter()
                .map(move |shape| CursorInk { shape, cut })
        })
        .collect()
}

fn pack_arrow_raw_ink(pack: &CursorPack) -> Vec<CursorInk> {
    role_raw_ink(pack, CursorRole::Arrow)
        .unwrap_or_else(|| vec![CursorInk::polygon(CURSOR_POLYGON)])
}

fn pack_role_or(
    pack: &CursorPack,
    role: CursorRole,
    fallback: impl FnOnce() -> Vec<CursorInk>,
) -> Vec<CursorInk> {
    let raw = role_raw_ink(pack, role).unwrap_or_else(fallback);
    apply_line_style(raw, pack.line_style)
}

fn pack_badged_ink(
    pack: &CursorPack,
    role: CursorRole,
    badge: &[CursorInk],
    scale: f32,
) -> Vec<CursorInk> {
    if let Some(custom) = role_raw_ink(pack, role) {
        return apply_line_style(custom, pack.line_style);
    }
    let mut ink = pack_arrow_raw_ink(pack);
    ink.extend(placed_ink(badge, scale, 0.0, CURSOR_BADGE_AT));
    apply_line_style(ink, pack.line_style)
}

fn pack_resize_ink(pack: &CursorPack, role: CursorRole, turn: f32) -> Vec<CursorInk> {
    if let Some(custom) = role_raw_ink(pack, role) {
        return apply_line_style(custom, pack.line_style);
    }
    if let Some(double_arrow) = role_raw_ink(pack, CursorRole::DoubleArrow) {
        return apply_line_style(
            placed_ink(&double_arrow, 1.0, turn, (0.0, 0.0)),
            pack.line_style,
        );
    }
    apply_line_style(double_arrow_ink(turn), pack.line_style)
}

fn pack_move_ink(pack: &CursorPack) -> Vec<CursorInk> {
    if let Some(custom) = role_raw_ink(pack, CursorRole::Move) {
        return apply_line_style(custom, pack.line_style);
    }
    if let Some(double_arrow) = role_raw_ink(pack, CursorRole::DoubleArrow) {
        let pieces: Vec<CursorPiece> = double_arrow
            .into_iter()
            .map(|piece| CursorPiece {
                shape: piece.shape,
                cut: piece.cut,
            })
            .collect();
        let ink = compose_move_pieces(&pieces)
            .into_iter()
            .map(|piece| CursorInk {
                shape: piece.shape,
                cut: piece.cut,
            })
            .collect();
        return apply_line_style(ink, pack.line_style);
    }
    let mut ink = double_arrow_ink(0.0);
    ink.extend(double_arrow_ink(CURSOR_QUARTER_TURN));
    apply_line_style(ink, pack.line_style)
}

/// A declarative pack with a dart for the arrow and cut ends and joins.
#[cfg(test)]
pub(super) const ANGULAR_CURSOR_PACK_JSON: &str = r#"{
  "line_style": "cut",
  "roles": {
    "arrow": {
      "shapes": [
        { "kind": "path", "d": "M 0 0 L 14 14 L 6.2 12.6 L 0 20 Z" }
      ]
    }
  }
}"#;

/// A declarative pack with a lancet arrow, a jewel-cut text beam, crosshair and double arrow.
#[cfg(test)]
pub(super) const CATHEDRAL_CURSOR_PACK_JSON: &str = r#"{
  "line_style": "cut",
  "roles": {
    "arrow": {
      "shapes": [
        { "kind": "path", "d": "M 0 0 L 7.4 5.6 L 13.8 12.6 L 8 13.1 L 10.8 18.2 L 9.2 22.8 L 6.2 18.8 L 4.6 14.5 L 0 19.4 L 0.4 9.8 Z" },
        { "kind": "path", "d": "M 3.5 6.8 L 6.7 9.5 L 5.2 12.1 L 2.6 9.7 Z", "cut": true }
      ]
    },
    "text": {
      "shapes": [
        { "kind": "path", "d": "M -0.9 -7 H 0.9 V 7 H -0.9 Z" },
        { "kind": "path", "d": "M -4 -8.4 L 0 -6.2 L 4 -8.4 L 0 -9.8 Z" },
        { "kind": "path", "d": "M -4 8.4 L 0 9.8 L 4 8.4 L 0 6.2 Z" },
        { "kind": "path", "d": "M 0 -2.2 L 2 0 L 0 2.2 L -2 0 Z" }
      ]
    },
    "crosshair": {
      "shapes": [
        { "kind": "path", "d": "M -10.2 0 L -6.2 -1.7 L -3.4 0 L -6.2 1.7 Z" },
        { "kind": "path", "d": "M 10.2 0 L 6.2 -1.7 L 3.4 0 L 6.2 1.7 Z" },
        { "kind": "path", "d": "M 0 -10.2 L -1.7 -6.2 L 0 -3.4 L 1.7 -6.2 Z" },
        { "kind": "path", "d": "M 0 10.2 L -1.7 6.2 L 0 3.4 L 1.7 6.2 Z" }
      ]
    },
    "double_arrow": {
      "shapes": [
        { "kind": "path", "d": "M -11.2 0 L -5 -5.6 L -6 -1.6 H -2.8 L 0 -3.6 L 2.8 -1.6 H 6 L 5 -5.6 L 11.2 0 L 5 5.6 L 6 1.6 H 2.8 L 0 3.6 L -2.8 1.6 H -6 L -5 5.6 Z" },
        { "kind": "path", "d": "M 0 -1.4 L 1.4 0 L 0 1.4 L -1.4 0 Z", "cut": true }
      ]
    }
  }
}"#;

#[cfg(test)]
pub(super) fn angular_cursor_pack() -> CursorPack {
    let pack: CursorPack =
        serde_json::from_str(ANGULAR_CURSOR_PACK_JSON).expect("angular cursor pack JSON parses");
    pack.validate().expect("angular cursor pack validates");
    pack
}

#[cfg(test)]
pub(super) fn cathedral_cursor_pack() -> CursorPack {
    let pack: CursorPack = serde_json::from_str(CATHEDRAL_CURSOR_PACK_JSON)
        .expect("cathedral cursor pack JSON parses");
    pack.validate().expect("cathedral cursor pack validates");
    pack
}

pub(super) fn standard_cursor_ink(cursor: PointerCursor) -> Vec<CursorInk> {
    match cursor {
        // Hiding is answered before any of this, with a cursor that has no
        // drawing at all; a figure is still named here so that nothing about
        // this function is unanswerable.
        PointerCursor::Default | PointerCursor::Hidden | PointerCursor::ClientSurface => {
            vec![CursorInk::polygon(CURSOR_POLYGON)]
        }
        PointerCursor::Pointer => pointing_hand_ink(),
        PointerCursor::Grab => open_hand_ink(),
        PointerCursor::Grabbing => closed_hand_ink(),
        PointerCursor::Text => text_beam_ink(),
        PointerCursor::VerticalText => {
            placed_ink(&text_beam_ink(), 1.0, CURSOR_QUARTER_TURN, (0.0, 0.0))
        }
        PointerCursor::Crosshair => crosshair_ink(),
        PointerCursor::Cell => cell_ink(),
        PointerCursor::EResize
        | PointerCursor::WResize
        | PointerCursor::EwResize
        | PointerCursor::ColResize => double_arrow_ink(0.0),
        PointerCursor::NResize
        | PointerCursor::SResize
        | PointerCursor::NsResize
        | PointerCursor::RowResize => double_arrow_ink(CURSOR_QUARTER_TURN),
        PointerCursor::NwResize | PointerCursor::SeResize | PointerCursor::NwseResize => {
            double_arrow_ink(CURSOR_EIGHTH_TURN)
        }
        PointerCursor::NeResize | PointerCursor::SwResize | PointerCursor::NeswResize => {
            double_arrow_ink(-CURSOR_EIGHTH_TURN)
        }
        PointerCursor::Move | PointerCursor::AllScroll | PointerCursor::AllResize => {
            let mut ink = double_arrow_ink(0.0);
            ink.extend(double_arrow_ink(CURSOR_QUARTER_TURN));
            ink
        }
        PointerCursor::Wait => hourglass_ink(),
        PointerCursor::Progress => badged_ink(&hourglass_ink(), CURSOR_HOURGLASS_BADGE_SIZE),
        PointerCursor::Help | PointerCursor::DndAsk => {
            badged_ink(&question_mark_ink(), CURSOR_BADGE_SIZE)
        }
        PointerCursor::Copy => badged_ink(&plus_ink(), CURSOR_BADGE_SIZE),
        PointerCursor::Alias => badged_ink(&shortcut_ink(), CURSOR_BADGE_SIZE),
        PointerCursor::ContextMenu => badged_ink(&menu_ink(), CURSOR_BADGE_SIZE),
        PointerCursor::NoDrop => badged_ink(&no_entry_ink(), CURSOR_NO_ENTRY_BADGE_SIZE),
        PointerCursor::NotAllowed => no_entry_ink(),
        PointerCursor::ZoomIn => magnifier_ink(true),
        PointerCursor::ZoomOut => magnifier_ink(false),
    }
}

pub(super) fn placed_ink(
    ink: &[CursorInk],
    scale: f32,
    turn: f32,
    offset: (f32, f32),
) -> Vec<CursorInk> {
    ink.iter()
        .map(|piece| piece.placed(scale, turn, offset))
        .collect()
}

pub(super) fn badged_ink(badge: &[CursorInk], scale: f32) -> Vec<CursorInk> {
    let mut ink = vec![CursorInk::polygon(CURSOR_POLYGON)];
    ink.extend(placed_ink(badge, scale, 0.0, CURSOR_BADGE_AT));
    ink
}

pub(super) fn double_arrow_ink(turn: f32) -> Vec<CursorInk> {
    vec![CursorInk::polygon(CURSOR_DOUBLE_ARROW_POLYGON).placed(1.0, turn, (0.0, 0.0))]
}

/// Pointing hand with hotspot at index fingertip. Finger creases and thumb web rely on placing
/// filled strokes ~1px apart—within each other's outline radius—so the outline color fills the
/// gaps.
pub(super) fn pointing_hand_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::stroke(&[(0.0, 1.3), (0.0, 11.0)], 1.3),
        CursorInk::stroke(&[(3.2, 7.6), (3.2, 11.5)], 1.05),
        CursorInk::stroke(&[(6.1, 8.5), (6.1, 12.0)], 1.05),
        CursorInk::stroke(&[(8.9, 9.5), (8.9, 12.5)], 1.0),
        CursorInk::closed_stroke(&[(1.4, 12.9), (7.0, 12.9), (7.2, 14.4), (1.4, 14.4)], 2.8),
        CursorInk::stroke(&[(-0.8, 14.2), (-3.6, 12.4), (-4.6, 10.4)], 1.25),
    ]
}

pub(super) fn open_hand_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::closed_stroke(&[(-4.0, 2.0), (4.0, 2.0), (4.0, 4.0), (-4.0, 4.0)], 3.0),
        CursorInk::stroke(&[(-4.0, -6.0), (-4.0, 2.0)], 1.0),
        CursorInk::stroke(&[(-1.0, -8.0), (-1.0, 2.0)], 1.0),
        CursorInk::stroke(&[(2.0, -8.0), (2.0, 2.0)], 1.0),
        CursorInk::stroke(&[(5.0, -6.0), (5.0, 2.0)], 1.0),
        CursorInk::stroke(&[(-5.0, 4.8), (-8.0, 3.0), (-9.4, 1.0)], 1.25),
    ]
}

pub(super) fn closed_hand_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::closed_stroke(&[(-4.0, 0.0), (4.0, 0.0), (4.0, 2.0), (-4.0, 2.0)], 3.0),
        CursorInk::stroke(&[(-5.0, -4.5), (-5.0, 0.0)], 1.0),
        CursorInk::stroke(&[(-2.0, -5.5), (-2.0, 0.0)], 1.0),
        CursorInk::stroke(&[(1.0, -5.5), (1.0, 0.0)], 1.0),
        CursorInk::stroke(&[(4.0, -4.5), (4.0, 0.0)], 1.0),
        CursorInk::stroke(&[(-5.0, 3.4), (-7.8, 1.8), (-8.8, -1.0)], 1.2),
    ]
}

pub(super) fn text_beam_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::stroke(&[(0.0, -7.0), (0.0, 7.0)], 1.0),
        CursorInk::stroke(&[(-3.0, -8.0), (3.0, -8.0)], 1.0),
        CursorInk::stroke(&[(-3.0, 8.0), (3.0, 8.0)], 1.0),
    ]
}

/// Four arms around an open middle: what is being aimed at stays visible
/// through the cursor aiming at it.
pub(super) fn crosshair_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::stroke(&[(-9.0, 0.0), (-4.0, 0.0)], 1.0),
        CursorInk::stroke(&[(4.0, 0.0), (9.0, 0.0)], 1.0),
        CursorInk::stroke(&[(0.0, -9.0), (0.0, -4.0)], 1.0),
        CursorInk::stroke(&[(0.0, 4.0), (0.0, 9.0)], 1.0),
    ]
}

/// The cross a table's cells are picked out with: the crosshair's arms joined
/// through the middle, which is what tells the two apart at a glance.
pub(super) fn cell_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::stroke(&[(-9.0, 0.0), (9.0, 0.0)], 1.0),
        CursorInk::stroke(&[(0.0, -9.0), (0.0, 9.0)], 1.0),
    ]
}

pub(super) fn hourglass_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::polygon(&[
            (-4.0, -7.0),
            (4.0, -7.0),
            (1.0, 0.0),
            (4.0, 7.0),
            (-4.0, 7.0),
            (-1.0, 0.0),
        ]),
        CursorInk::stroke(&[(-5.0, -8.0), (5.0, -8.0)], 1.0),
        CursorInk::stroke(&[(-5.0, 8.0), (5.0, 8.0)], 1.0),
        CursorInk::polygon(&[(-2.5, -5.0), (2.5, -5.0), (0.0, 0.5)]).cut(),
    ]
}

/// The barred circle a refusal is drawn as, standing on its own for
/// `not-allowed` and shrunk to a badge for `no-drop`.
pub(super) fn no_entry_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::ring((0.0, 0.0), 6.5, 1.5),
        CursorInk::stroke(&[(-4.0, -4.0), (4.0, 4.0)], 1.5),
    ]
}

pub(super) fn magnifier_ink(magnifying: bool) -> Vec<CursorInk> {
    let mut ink = vec![
        CursorInk::disc((0.0, 0.0), 5.5),
        CursorInk::stroke(&[(4.0, 4.0), (8.5, 8.5)], 1.5),
        CursorInk::stroke(&[(-3.0, 0.0), (3.0, 0.0)], 1.0).cut(),
    ];
    if magnifying {
        ink.push(CursorInk::stroke(&[(0.0, -3.0), (0.0, 3.0)], 1.0).cut());
    }
    ink
}

pub(super) fn question_mark_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::stroke(
            &[
                (-2.6, -2.0),
                (-2.0, -3.6),
                (0.0, -4.2),
                (2.0, -3.6),
                (2.6, -2.0),
                (1.8, -0.4),
                (0.2, 0.6),
                (0.0, 2.0),
            ],
            1.0,
        ),
        CursorInk::disc((0.0, 4.2), 1.2),
    ]
}

pub(super) fn plus_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::stroke(&[(-3.5, 0.0), (3.5, 0.0)], 1.0),
        CursorInk::stroke(&[(0.0, -3.5), (0.0, 3.5)], 1.0),
    ]
}

pub(super) fn menu_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::closed_stroke(&[(-3.5, -4.0), (3.5, -4.0), (3.5, 4.0), (-3.5, 4.0)], 1.0),
        CursorInk::stroke(&[(-1.5, -1.0), (1.5, -1.0)], 0.75),
        CursorInk::stroke(&[(-1.5, 1.5), (1.5, 1.5)], 0.75),
    ]
}

pub(super) fn shortcut_ink() -> Vec<CursorInk> {
    vec![
        CursorInk::stroke(&[(-3.5, 3.5), (1.5, -1.5)], 1.0),
        CursorInk::polygon(&[(4.5, -4.5), (4.5, 1.0), (-1.0, -4.5)]),
    ]
}

/// Size multiplier while shaking (3x resting CURSOR_POLYGON). Scales about the (0, 0) tip hotspot
/// so a grown arrow still points at the exact same pixel.
pub(super) const CURSOR_LIVELY_SIZE: f32 = 3.0;
/// Minimum shake in logical px/s (~40 px each way, 5x/s) before the cursor grows; ignores fast
/// straight carries, landing overshoot, and mouse fidgeting.
pub(super) const CURSOR_RESTING_SHAKE: f64 = 800.0;
/// Multiplier above CURSOR_RESTING_SHAKE for full growth; fixes the shrink pace in halvings
/// regardless of threshold (guarded by the_arrows_pace_holds_whatever_the_growth_is_tuned_to) and
/// avoids size-stepping.
pub(super) const CURSOR_SHAKE_SPAN: f64 = 5.0;
/// The measured shake at which the arrow stands fully grown. Between the
/// threshold and here the size is interpolated, and above it the measure is
/// held, so this is also the hardest shake the arrow has an answer for.
pub(super) const CURSOR_LIVELY_SHAKE: f64 = CURSOR_RESTING_SHAKE * CURSOR_SHAKE_SPAN;
/// Default shake decay half-life in seconds (overridden by theme motion.pointer_growth /
/// shake_half_life): spans wrist reversals without pulsing while still settling promptly.
pub(super) const CURSOR_SHAKE_HALF_LIFE: f64 = 0.16;

/// How long the measure takes to fall to half of itself, in seconds: the
/// theme's `motion.pointer_growth`, whatever reduced motion says, because it
/// is also how a shake is told from a fidget.
pub(super) fn shake_half_life() -> f64 {
    seeddesk_ui::appearance::theme::with(|theme| theme.motion.pointer_growth)
        .map_or(CURSOR_SHAKE_HALF_LIFE, |settle| settle.half_life_seconds())
}

/// The same decay stated as the time constant the exponential form of it uses,
/// which is also the window the motion feeding the measure is gathered over.
/// Dividing by this window is what turns gathered pixels into pixels a second.
pub(super) fn shake_window() -> f64 {
    shake_half_life() / std::f64::consts::LN_2
}

/// Whether the arrow animates back down step by step; when false (reduced motion or disabled in
/// theme), it stays grown while shaking and snaps back to rest once decayed.
pub(super) fn cursor_settles() -> bool {
    seeddesk_ui::appearance::motion::running(|motion| motion.pointer_growth).is_some()
}
/// Animation wake interval in microseconds (<1 frame at 60 Hz) requested only while grown so a
/// stationary pointer continues decaying back to rest.
pub(super) const CURSOR_ANIMATION_MICROS: u64 = 15_000;
/// Discrete rasterized growth steps cached per render scale; bounds raster/memory cost while
/// keeping each step over 3x growth finer than one pixel of edge movement.
pub(super) const CURSOR_SIZE_STEPS: u32 = 24;

/// Kept outside DesktopState because Instant cannot be serialized across generation reloads; the
/// resulting size travels in GenerationState::cursor_growth so reloads keep the size and re-measure
/// from there.
pub(super) struct PointerMotionRecord {
    pub(super) at: Instant,
    pub(super) position: Point,
    /// Ground the pointer covered lately, in logical pixels, decayed
    /// continuously toward nothing.
    pub(super) travel: f64,
    /// Exponentially decayed displacement vector (same decay as travel): straight motion keeps
    /// |drift| == travel, while shaking cancels drift so travel - |drift| isolates shake.
    pub(super) drift: Point,
}

thread_local! {
    pub(super) static POINTER_MOTION: RefCell<Option<PointerMotionRecord>> = const { RefCell::new(None) };
    #[cfg(test)]
    pub(super) static FIXED_POINTER_CLOCK: Cell<Option<Instant>> = const { Cell::new(None) };
}

#[cfg(test)]
pub(super) fn forget_pointer_motion() {
    POINTER_MOTION.with(|record| *record.borrow_mut() = None);
    FIXED_POINTER_CLOCK.with(|clock| clock.set(None));
}

#[cfg(test)]
pub(super) fn fix_pointer_clock(at: Instant) {
    FIXED_POINTER_CLOCK.with(|clock| clock.set(Some(at)));
}

pub(super) fn pointer_now() -> Instant {
    #[cfg(test)]
    {
        if let Some(fixed) = FIXED_POINTER_CLOCK.with(Cell::get) {
            return fixed;
        }
    }
    seeddesk_core::clock::behaviour()
}

/// Folds a motion into the low-pass travel/drift filters and returns the shake. Integrating motion
/// avoids collapsing at shake turns and stays independent of broker coalescing (once per loop turn,
/// not per mouse report).
pub(super) fn note_pointer_motion(position: Point) -> f64 {
    let now = pointer_now();
    POINTER_MOTION.with(|record| {
        let mut record = record.borrow_mut();
        let folded = match record.as_ref() {
            Some(previous) => fold_pointer_motion(previous, position, now),
            // The first motion after a reload says where the pointer is, not
            // how it got there.
            None => PointerMotionRecord {
                at: now,
                position,
                travel: 0.0,
                drift: Point { x: 0.0, y: 0.0 },
            },
        };
        let shake = measured_shake(&folded, 1.0);
        *record = Some(folded);
        shake
    })
}

pub(super) fn fold_pointer_motion(
    previous: &PointerMotionRecord,
    position: Point,
    now: Instant,
) -> PointerMotionRecord {
    let step = Point {
        x: position.x - previous.position.x,
        y: position.y - previous.position.y,
    };
    let decay = pointer_measure_decay(elapsed_seconds(previous.at, now));
    capped_measure(PointerMotionRecord {
        at: now,
        position,
        travel: previous.travel * decay + step.x.hypot(step.y),
        drift: Point {
            x: previous.drift.x * decay + step.x,
            y: previous.drift.y * decay + step.y,
        },
    })
}

/// Clamps measure to CURSOR_LIVELY_SHAKE (scaling travel and drift together to keep directionality)
/// so hard shakes begin shrinking immediately on stop, and resets non-finite values so an unchecked
/// NaN event cannot poison POINTER_MOTION.
pub(super) fn capped_measure(mut record: PointerMotionRecord) -> PointerMotionRecord {
    if !(record.travel.is_finite() && record.drift.x.is_finite() && record.drift.y.is_finite()) {
        record.travel = 0.0;
        record.drift = Point { x: 0.0, y: 0.0 };
        return record;
    }
    let shake = measured_shake(&record, 1.0);
    if shake > CURSOR_LIVELY_SHAKE {
        let held = CURSOR_LIVELY_SHAKE / shake;
        record.travel *= held;
        record.drift = Point {
            x: record.drift.x * held,
            y: record.drift.y * held,
        };
    }
    record
}

/// Returns current shake by decaying the stored record to now; computing decay on read lets
/// animation timer wakes settle a stationary pointer.
pub(super) fn pointer_shake() -> f64 {
    let now = pointer_now();
    POINTER_MOTION.with(|record| {
        record.borrow().as_ref().map_or(0.0, |record| {
            measured_shake(
                record,
                pointer_measure_decay(elapsed_seconds(record.at, now)),
            )
        })
    })
}

pub(super) fn pointer_measure_decay(elapsed: f64) -> f64 {
    0.5f64.powf(elapsed / shake_half_life())
}

/// The shake a record stands for once `decay` more of it has passed, in logical
/// pixels a second. Both halves decay alike, so the decay divides out of the
/// difference and only scales it.
pub(super) fn measured_shake(record: &PointerMotionRecord, decay: f64) -> f64 {
    let doubled_back = record.travel - record.drift.x.hypot(record.drift.y);
    let shake = doubled_back.max(0.0) * decay / shake_window();
    // Nothing has checked the pointer position an event carries by the time it
    // is measured, and a position that is not a number would otherwise leave a
    // measure that stays one for the life of the generation.
    if shake.is_finite() {
        shake
    } else {
        0.0
    }
}

pub(super) fn elapsed_seconds(at: Instant, now: Instant) -> f64 {
    now.saturating_duration_since(at).as_secs_f64()
}

/// Maps shake to step 0..=CURSOR_SIZE_STEPS logarithmically so exponential decay shrinks at a
/// uniform visual pace (avoiding an initial steep drop then crawl) and doubling shake adds a fixed
/// step.
pub(super) fn cursor_growth_for(shake: f64) -> u32 {
    if shake <= CURSOR_RESTING_SHAKE {
        return 0;
    }
    if !cursor_settles() {
        return CURSOR_SIZE_STEPS;
    }
    let grown =
        (shake / CURSOR_RESTING_SHAKE).ln() / (CURSOR_LIVELY_SHAKE / CURSOR_RESTING_SHAKE).ln();
    (grown.clamp(0.0, 1.0) * f64::from(CURSOR_SIZE_STEPS)).round() as u32
}

pub(super) fn cursor_size(growth: u32) -> f32 {
    let growth = growth.min(CURSOR_SIZE_STEPS);
    1.0 + (CURSOR_LIVELY_SIZE - 1.0) * growth as f32 / CURSOR_SIZE_STEPS as f32
}

/// Bounds untrusted restored state since it keys the rasterization cache.
pub(super) fn cursor_growth(state: &DesktopState) -> u32 {
    generation_state(state).cursor_growth.min(CURSOR_SIZE_STEPS)
}

/// Skip no-op writes to avoid state serialization on every pointer event.
pub(super) fn set_cursor_growth(state: &mut DesktopState, growth: u32) {
    note_cursor_growth(generation_state(state).cursor_growth, growth);
    if generation_state(state).cursor_growth != growth {
        update_generation_state(state, |generation| generation.cursor_growth = growth);
    }
}

/// Updates cursor growth from current decayed shake; called on animation wakes so a stationary
/// pointer shrinks back to rest.
pub(super) fn settle_cursor_growth(state: &mut DesktopState) {
    set_cursor_growth(state, cursor_growth_for(pointer_shake()));
}

/// When a grown arrow next needs the desktop asked again: a step of its way
/// back while it settles, or — when it does not settle step by step — the
/// moment the shake has died away and it is back at rest.
pub(super) fn cursor_growth_wake(state: &DesktopState) -> Option<u64> {
    if cursor_growth(state) == 0 {
        return None;
    }
    if cursor_settles() {
        return Some(CURSOR_ANIMATION_MICROS);
    }
    let shake = pointer_shake();
    if shake <= CURSOR_RESTING_SHAKE {
        return Some(MIN_DESKTOP_WAKE_MICROS);
    }
    // The measure halves every half-life, so it reaches the threshold after
    // as many half-lives as the shake is doublings above it.
    let seconds = (shake / CURSOR_RESTING_SHAKE).log2() * shake_half_life();
    Some(((seconds * 1e6).ceil() as u64).max(MIN_DESKTOP_WAKE_MICROS))
}

/// Samples continuous cursor shapes per (cursor, device scale, growth step) and caches them, as
/// scene refreshes run on every pointer motion. Shake growth applies to whichever cursor is active,
/// not just the arrow.
pub(super) fn cursor_spans(
    grid: OutputGrid,
    growth: u32,
    cursor: PointerCursor,
) -> Vec<CursorSpan> {
    if cursor == PointerCursor::Hidden {
        return hidden_cursor(grid);
    }
    cursor_art(cursor, grid.scale_percent, growth)
        .as_ref()
        .clone()
}

/// Broker rejects states with zero cursor spans; hide via a 1px near-transparent hotspot span.
pub(super) fn hidden_cursor(grid: OutputGrid) -> Vec<CursorSpan> {
    let pixel = device_pixel_scene_units(1, grid.scale_percent);
    vec![CursorSpan {
        dx: 0,
        dy: 0,
        width: pixel,
        height: pixel,
        rgba: HIDDEN_CURSOR_RGBA,
    }]
}

/// Broker requires non-empty spans; place the 1px green span on an outline pixel so independent
/// hotspot/edge rounding won't paint inside the snip.
pub(super) fn snip_corner_cursor(
    grid: OutputGrid,
    selection: Rect,
    origin: Point,
    pointer: Point,
) -> Vec<CursorSpan> {
    let scale = grid.scale_percent;
    let hotspot_device = |logical: f64, output_origin: i32| {
        let relative = (logical - f64::from(output_origin)) * f64::from(SCENE_UNITS_PER_PIXEL);
        i32::try_from(scene_device_pixel(relative.round() as i64, scale))
            .expect("a pointer on the output has a device pixel")
    };
    let left = grid.device_x(selection.x);
    let top = grid.device_y(selection.y);
    let right = grid.device_x(selection.right());
    let bottom = grid.device_y(selection.bottom());
    let target_x = if pointer.x < origin.x {
        left
    } else {
        right - 1
    };
    let target_y = if pointer.y < origin.y {
        top
    } else {
        bottom - 1
    };
    let hotspot_x = hotspot_device(pointer.x, grid.output.x);
    let hotspot_y = hotspot_device(pointer.y, grid.output.y);
    let axis = |target: i32, hotspot: i32| {
        let device = target - hotspot;
        let start = grid.device_units(device);
        let end = grid.device_units(device + 1);
        (start, end - start)
    };
    let (dx, width) = axis(target_x, hotspot_x);
    let (dy, height) = axis(target_y, hotspot_y);
    vec![CursorSpan {
        dx,
        dy,
        width,
        height,
        rgba: seed_rgba(),
    }]
}

/// Centered scene-grid crosshair (open center keeps queried pixel visible). Emits fill spans before
/// wider outline spans (front-to-back order) and grows the outline outward so arm and gap
/// dimensions stay exact.
pub(super) fn widget_crosshair_cursor() -> Vec<CursorSpan> {
    let unit = SCENE_UNITS_PER_PIXEL;
    let arm = 12 * unit;
    let gap = 4 * unit;
    let fill = 3 * unit;
    let stroke = unit;
    let mut spans = Vec::new();
    for (rgba, grown) in [(cursor_fill_rgba(), 0), (cursor_outline_rgba(), stroke)] {
        let half = fill / 2 + grown;
        let length = arm - gap + 2 * grown;
        for (dx, dy, width, height) in [
            (-arm - grown, -half, length, 2 * half),
            (gap - grown, -half, length, 2 * half),
            (-half, -arm - grown, 2 * half, length),
            (-half, gap - grown, 2 * half, length),
        ] {
            spans.push(CursorSpan {
                dx,
                dy,
                width,
                height,
                rgba,
            });
        }
    }
    spans
}

/// Collapses the cursor to 1 device pixel while a resize zone is armed; the visible arrow is drawn
/// as hotspot-centered scene elements so it stacks above all windows and shares shell damage
/// tracking.
pub(super) fn resize_dot_cursor(grid: OutputGrid) -> Vec<CursorSpan> {
    let pixel = device_pixel_scene_units(1, grid.scale_percent);
    vec![CursorSpan {
        dx: 0,
        dy: 0,
        width: pixel,
        height: pixel,
        rgba: cursor_outline_rgba(),
    }]
}

/// Interactive border straddling every window edge: a pointer within these
/// distances inside or outside an edge targets a resize instead of the client.
pub(super) const RESIZE_BAND_INSIDE: i32 = 4;
pub(super) const RESIZE_BAND_OUTSIDE: i32 = 4;
/// Within this distance from a corner, measured along the edge, an edge zone
/// becomes the adjacent corner zone and resizes both axes.
pub(super) const RESIZE_CORNER: i32 = 16;
pub(super) const RESIZE_MIN_WIDTH: i32 = 160;
pub(super) const RESIZE_MIN_HEIGHT: i32 = 120;
/// evdev BTN_LEFT, the only button that starts an edge resize.
pub(super) const RESIZE_BUTTON: u32 = 0x110;
/// How close the pointer hotspot must be to an output edge before a window
/// being carried there offers the corresponding snap slot. Logical pixels
/// keep the target the same physical hand movement at every render scale.
pub(super) const WINDOW_SNAP_EDGE: f64 = 16.0;
/// Minimum width/height (in work-area coordinates, above bars) kept on-screen across
/// multi-display/outer edges so windows stay grabbable; windows smaller than 64px in an axis keep
/// all of that axis.
pub(super) const WINDOW_KEPT_ON_SCREEN: i32 = 64;
