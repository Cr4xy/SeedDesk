//! One active preedit layout and field geometry over the shared font cache.
use crate::primitives::{lay_text_line, scene_within};
use crate::raster::{shell_line, uncached_shell_line, OutputGrid, ShellFont};
use seeddesk_core::{desktop_protocol::SolidSceneElement, model::Rect};
use std::{cell::RefCell, sync::Arc};
#[derive(Clone)]
struct ShapedPreedit {
    line: Arc<seeddesk_ui::text_layout::LineLayout>,
    boundaries: Arc<[usize]>,
}

struct ActivePreeditLayout {
    target: seeddesk_ui::composition::Target,
    font: (
        seeddesk_ui::appearance::theme::Face,
        Option<seeddesk_ui::text_layout::FaceId>,
        u32,
    ),
    source_len: usize,
    replacement: std::ops::Range<usize>,
    preedit: String,
    shaped: ShapedPreedit,
}

thread_local! {
    // One live owner, never an LRU of ended composition text. The input
    // adapter clears this immediately on cancellation or target withdrawal.
    static ACTIVE_PREEDIT_LAYOUT: RefCell<Option<ActivePreeditLayout>> = const { RefCell::new(None) };
    #[cfg(any(test, feature = "test-support"))]
    static PREEDIT_LAYOUT_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn clear_shell_preedit_layout() {
    ACTIVE_PREEDIT_LAYOUT.with(|cache| *cache.borrow_mut() = None);
}

#[cfg(any(test, feature = "test-support"))]
pub fn preedit_layout_owner() -> Option<seeddesk_ui::composition::Target> {
    ACTIVE_PREEDIT_LAYOUT.with(|cache| cache.borrow().as_ref().map(|entry| entry.target))
}

#[cfg(any(test, feature = "test-support"))]
pub fn preedit_layout_build_count() -> usize {
    PREEDIT_LAYOUT_BUILDS.with(std::cell::Cell::get)
}

fn shaped_preedit(
    font: ShellFont,
    source: &str,
    replacement: std::ops::Range<usize>,
    preedit: &seeddesk_ui::composition::Preedit,
    target: Option<seeddesk_ui::composition::Target>,
) -> ShapedPreedit {
    let font_key = (font.face, font.effective_bundle_face(), font.size.to_bits());
    if let Some(target) = target {
        if let Some(shaped) = ACTIVE_PREEDIT_LAYOUT.with(|cache| {
            cache
                .borrow()
                .as_ref()
                .filter(|entry| {
                    entry.target == target
                        && entry.font == font_key
                        && entry.source_len == source.len()
                        && entry.replacement == replacement
                        && entry.preedit == preedit.text
                })
                .map(|entry| entry.shaped.clone())
        }) {
            return shaped;
        }
        clear_shell_preedit_layout();
    }
    let mut shown = String::with_capacity(source.len() - replacement.len() + preedit.text.len());
    shown.push_str(&source[..replacement.start]);
    shown.push_str(&preedit.text);
    shown.push_str(&source[replacement.end..]);
    #[cfg(any(test, feature = "test-support"))]
    PREEDIT_LAYOUT_BUILDS.with(|count| count.set(count.get() + 1));
    let shaped = ShapedPreedit {
        line: Arc::new(uncached_shell_line(font, &shown)),
        boundaries: seeddesk_ui::text_layout::grapheme_boundaries(&shown).into(),
    };
    // Glyph metadata and boundaries retain no committed source string. An
    // oversized line can still paint, but never grows the retained owner.
    let bytes = preedit
        .text
        .len()
        .saturating_add(shaped.boundaries.len() * std::mem::size_of::<usize>())
        .saturating_add(
            shaped.line.glyphs.capacity()
                * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>(),
        )
        .saturating_add(
            shaped.line.clusters.capacity()
                * std::mem::size_of::<seeddesk_ui::text_layout::Cluster>(),
        )
        .saturating_add(
            shaped.line.carets.capacity()
                * std::mem::size_of::<seeddesk_ui::text_layout::CaretStop>(),
        );
    if let Some(target) = target.filter(|_| bytes <= 8 * 1024 * 1024) {
        ACTIVE_PREEDIT_LAYOUT.with(|cache| {
            *cache.borrow_mut() = Some(ActivePreeditLayout {
                target,
                font: font_key,
                source_len: source.len(),
                replacement,
                preedit: preedit.text.clone(),
                shaped: shaped.clone(),
            })
        });
    }
    shaped
}

/// One field's painted line, in desktop logical coordinates. Horizontal
/// scrolling clips the complete shaped line rather than reshaping a substring:
/// Arabic joining, ligatures and bidi affinities survive a narrow field.
pub struct ShellTextGeometry {
    pub line: Arc<seeddesk_ui::text_layout::LineLayout>,
    pub origin_x: i32,
    pub text: Rect,
    pub caret: Option<Rect>,
    pub anchor: Rect,
    pub selection: Vec<Rect>,
    pub preedit: Vec<Rect>,
    replacement: Option<(std::ops::Range<usize>, usize)>,
}

impl ShellTextGeometry {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(
        font: ShellFont,
        source: &str,
        caret: seeddesk_ui::text_layout::Caret,
        selection: Option<std::ops::Range<usize>>,
        preedit: Option<&seeddesk_ui::composition::Preedit>,
        text: Rect,
        caret_box: Rect,
    ) -> Self {
        Self::build(
            font,
            source,
            caret,
            selection,
            preedit.map(|preedit| (preedit, None)),
            text,
            caret_box,
        )
    }

    pub fn composing(
        font: ShellFont,
        source: &str,
        caret: seeddesk_ui::text_layout::Caret,
        selection: Option<std::ops::Range<usize>>,
        preedit: Option<(
            &seeddesk_ui::composition::Preedit,
            seeddesk_ui::composition::Target,
        )>,
        text: Rect,
        caret_box: Rect,
    ) -> Self {
        Self::build(
            font,
            source,
            caret,
            selection,
            preedit.map(|(preedit, target)| (preedit, Some(target))),
            text,
            caret_box,
        )
    }

    fn build(
        font: ShellFont,
        source: &str,
        caret: seeddesk_ui::text_layout::Caret,
        selection: Option<std::ops::Range<usize>>,
        preedit: Option<(
            &seeddesk_ui::composition::Preedit,
            Option<seeddesk_ui::composition::Target>,
        )>,
        text: Rect,
        caret_box: Rect,
    ) -> Self {
        use seeddesk_ui::text_layout::{floor_grapheme_boundary, Affinity, Caret};
        let caret = Caret {
            byte: floor_grapheme_boundary(source, caret.byte),
            ..caret
        };
        let valid = preedit.filter(|(p, _)| p.validate().is_ok() && !p.text.is_empty());
        let (line, shown_caret, selected, underlined, replacement) = match valid {
            Some((preedit, target)) => {
                let replaced = selection.clone().unwrap_or(caret.byte..caret.byte);
                let low = floor_grapheme_boundary(source, replaced.start);
                let high = seeddesk_ui::text_layout::ceil_grapheme_boundary(source, replaced.end);
                let shaped = shaped_preedit(font, source, low..high, preedit, target);
                let positions = (
                    usize::try_from(preedit.cursor_begin).ok(),
                    usize::try_from(preedit.cursor_end).ok(),
                );
                let shown_caret = positions.0.map(|offset| Caret {
                    byte: shaped.boundaries[shaped
                        .boundaries
                        .partition_point(|&byte| byte <= low + offset)
                        .saturating_sub(1)],
                    affinity: Affinity::Leading,
                });
                let selected = match positions {
                    (Some(begin), Some(end)) if begin != end => {
                        Some(low + begin.min(end)..low + begin.max(end))
                    }
                    _ => None,
                };
                (
                    shaped.line,
                    shown_caret,
                    selected,
                    Some(low..low + preedit.text.len()),
                    Some((low..high, preedit.text.len())),
                )
            }
            None => (shell_line(font, source), Some(caret), selection, None, None),
        };
        Self::from_line(
            line,
            shown_caret,
            selected,
            underlined,
            replacement,
            text,
            caret_box,
        )
    }

    /// A trusted local response has no external composition and never keeps
    /// its source in the layout or image caches.
    pub fn sensitive(
        font: ShellFont,
        source: &str,
        caret: seeddesk_ui::text_layout::Caret,
        selection: Option<std::ops::Range<usize>>,
        text: Rect,
        caret_box: Rect,
    ) -> Self {
        let caret = seeddesk_ui::text_layout::Caret {
            byte: seeddesk_ui::text_layout::floor_grapheme_boundary(source, caret.byte),
            ..caret
        };
        Self::from_line(
            Arc::new(uncached_shell_line(font, source)),
            Some(caret),
            selection,
            None,
            None,
            text,
            caret_box,
        )
    }

    fn from_line(
        line: Arc<seeddesk_ui::text_layout::LineLayout>,
        shown_caret: Option<seeddesk_ui::text_layout::Caret>,
        selected: Option<std::ops::Range<usize>>,
        underlined: Option<std::ops::Range<usize>>,
        replacement: Option<(std::ops::Range<usize>, usize)>,
        text: Rect,
        caret_box: Rect,
    ) -> Self {
        let anchor_caret = shown_caret.unwrap_or_else(|| seeddesk_ui::text_layout::Caret {
            byte: replacement
                .as_ref()
                .map_or(0, |(range, length)| range.start + length),
            affinity: seeddesk_ui::text_layout::Affinity::Trailing,
        });
        let x = line.caret_x(anchor_caret).unwrap_or(0.0);
        let scroll = (x - text.width.max(0) as f32)
            .max(0.0)
            .min((line.width - text.width.max(0) as f32).max(0.0))
            .round() as i32;
        let origin_x = text.x - scroll;
        let rectangles = |range| {
            line.selection_rectangles(range)
                .into_iter()
                .filter_map(|r| {
                    let left = (origin_x + r.x.round() as i32).max(text.x);
                    let right = (origin_x + (r.x + r.width).round() as i32).min(text.right());
                    (left < right).then_some(Rect {
                        x: left,
                        width: right - left,
                        ..caret_box
                    })
                })
                .collect()
        };
        let selection = selected.map_or_else(Vec::new, rectangles);
        let preedit = underlined.map_or_else(Vec::new, rectangles);
        let anchor = Rect {
            x: (origin_x + x.round() as i32).clamp(text.x, text.right().max(text.x)),
            ..caret_box
        };
        let caret = shown_caret.map(|_| anchor);
        Self {
            line,
            origin_x,
            text,
            caret,
            anchor,
            selection,
            preedit,
            replacement,
        }
    }

    pub fn hit_test(&self, x: f64) -> seeddesk_ui::text_layout::Caret {
        let mut caret = self.line.hit_test((x - f64::from(self.origin_x)) as f32);
        if let Some((source, inserted)) = &self.replacement {
            caret.byte = if caret.byte < source.start {
                caret.byte
            } else if caret.byte <= source.start + inserted {
                source.start
            } else {
                caret.byte - inserted + source.len()
            };
        }
        caret
    }

    pub fn paint(
        &self,
        elements: &mut Vec<SolidSceneElement>,
        grid: OutputGrid,
        font: ShellFont,
        rgba: [u8; 4],
    ) {
        // Runs use the same glyph index, baseline and pixel positions as the
        // cached image path. Clip after lowering so no edge cuts a source range.
        // A field selects its own text, so what it holds is no shown text.
        let start = elements.len();
        lay_text_line(
            elements,
            grid,
            font,
            &self.line,
            self.origin_x,
            self.text.y,
            rgba,
        );
        let mut end = start;
        for index in start..elements.len() {
            if let Some(rectangle) = scene_within(elements[index].rectangle, self.text) {
                elements[index].rectangle = rectangle;
                elements.swap(end, index);
                end += 1;
            }
        }
        elements.truncate(end);
    }
}
