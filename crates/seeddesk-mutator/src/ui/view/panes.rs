use super::*;
use crate::handover_band;
use crate::input_area_height;
use crate::render_draft;
use crate::render_transcript;
use crate::spaced;
use crate::with_transcript_density;
use crate::TranscriptHover;
use crate::TRANSCRIPT_BOTTOM_GAP;

/// Discrete pane density tiers (spacing shrinks before font size) so resizing or adding a chat
/// never causes continuous 1px reflows; `Dense` also folds tool activity and long messages/code
/// blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PaneDensity {
    Normal,
    Compact,
    Dense,
}

impl PaneDensity {
    pub(crate) const ALL: [PaneDensity; 3] = [
        PaneDensity::Normal,
        PaneDensity::Compact,
        PaneDensity::Dense,
    ];

    /// The share of the person's own text size a pane draws its text at.
    /// Dense is the floor: eight tenths of the chosen size, and never below
    /// the smallest size SeedDesk offers anywhere.
    pub(crate) fn text_percent(self) -> u32 {
        match self {
            PaneDensity::Normal => 100,
            PaneDensity::Compact => 90,
            PaneDensity::Dense => 80,
        }
    }

    pub(crate) fn spacing_percent(self) -> i32 {
        match self {
            PaneDensity::Normal => 100,
            PaneDensity::Compact => 65,
            PaneDensity::Dense => 45,
        }
    }

    pub(crate) fn folds(self) -> bool {
        self == PaneDensity::Dense
    }

    /// The narrowest a pane may be at this density: room for a reading
    /// measure of about forty characters at its text size, with the margins
    /// it keeps.
    fn minimum_width(self) -> i32 {
        seeddesk_ui::appearance::metric(match self {
            PaneDensity::Normal => 560,
            PaneDensity::Compact => 420,
            PaneDensity::Dense => 300,
        })
    }

    /// The shortest a pane may be at this density: its title line and a few
    /// messages.
    fn minimum_height(self) -> i32 {
        seeddesk_ui::appearance::metric(match self {
            PaneDensity::Normal => 320,
            PaneDensity::Compact => 220,
            PaneDensity::Dense => 140,
        })
    }

    pub(crate) fn gap(self) -> i32 {
        seeddesk_ui::appearance::metric(match self {
            PaneDensity::Normal => 10,
            PaneDensity::Compact => 6,
            PaneDensity::Dense => 4,
        })
    }

    pub(crate) fn title_height(self) -> i32 {
        seeddesk_ui::appearance::metric(match self {
            PaneDensity::Normal => 30,
            PaneDensity::Compact => 26,
            PaneDensity::Dense => 22,
        })
    }

    pub(crate) fn title_text_size(self) -> f32 {
        seeddesk_ui::appearance::text_pixels(match self {
            PaneDensity::Normal => 14.0,
            PaneDensity::Compact => 13.0,
            PaneDensity::Dense => 12.0,
        })
    }

    pub(crate) fn waiting_height(self) -> i32 {
        seeddesk_ui::appearance::metric(match self {
            PaneDensity::Normal => 28,
            PaneDensity::Compact => 24,
            PaneDensity::Dense => 22,
        })
    }

    pub(crate) fn diagnostic_name(self) -> &'static str {
        match self {
            PaneDensity::Normal => "normal",
            PaneDensity::Compact => "compact",
            PaneDensity::Dense => "dense",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaneGrid {
    pub(crate) density: PaneDensity,
    pub(crate) panes: Vec<Area>,
}

/// Lays out `count` panes in reading order, picking the roomiest `PaneDensity` whose minimums all
/// panes meet and stretching an incomplete last row full-width; falls back to shrinking `Dense`
/// panes rather than dropping any selected chat.
pub(crate) fn chat_pane_grid(area: Area, count: usize) -> PaneGrid {
    let theme = mutator_theme();
    // Widest a pane is worth growing before another column is the better use
    // of the room: past this, a transcript only gains empty space beside its
    // bubbles.
    let useful_width = theme.metric(theme.spacing().window.useful_pane_width);
    let count = count.max(1);
    let arrangement = |density: PaneDensity, columns: usize| {
        let rows = count.div_ceil(columns);
        let gap = density.gap();
        let columns_i = i32::try_from(columns).unwrap_or(i32::MAX);
        let rows_i = i32::try_from(rows).unwrap_or(i32::MAX);
        let width = (area.width - gap * (columns_i + 1)) / columns_i;
        let height = (area.height - gap * (rows_i + 1)) / rows_i;
        (rows, width, height)
    };
    let mut chosen: Option<(PaneDensity, usize)> = None;
    'densities: for density in PaneDensity::ALL {
        let mut best: Option<(i64, usize)> = None;
        for columns in 1..=count {
            let (_, width, height) = arrangement(density, columns);
            if width < density.minimum_width() || height < density.minimum_height() {
                continue;
            }
            let score = i64::from(width.min(useful_width)) * i64::from(height);
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, columns));
            }
        }
        if let Some((_, columns)) = best {
            chosen = Some((density, columns));
            break 'densities;
        }
    }
    let (density, columns) = chosen.unwrap_or_else(|| {
        // Nothing gives every pane even Dense's minimum: keep the panes as
        // close to it as the room allows in both directions.
        let density = PaneDensity::Dense;
        let columns = (1..=count)
            .max_by_key(|&columns| {
                let (_, width, height) = arrangement(density, columns);
                let across = i64::from(width.max(0)) * 1000 / i64::from(density.minimum_width());
                let down = i64::from(height.max(0)) * 1000 / i64::from(density.minimum_height());
                (across.min(down), std::cmp::Reverse(columns))
            })
            .unwrap_or(1);
        (density, columns)
    });
    let (rows, _, height) = arrangement(density, columns);
    let gap = density.gap();
    let mut panes = Vec::with_capacity(count);
    for row in 0..rows {
        let in_row = if row + 1 == rows {
            count - columns * (rows - 1)
        } else {
            columns
        };
        let in_row_i = i32::try_from(in_row).unwrap_or(i32::MAX).max(1);
        let width = ((area.width - gap * (in_row_i + 1)) / in_row_i).max(1);
        let row_i = i32::try_from(row).unwrap_or(i32::MAX);
        for column in 0..in_row_i {
            panes.push(Area {
                x: area.x + gap + column * (width + gap),
                y: area.y + gap + row_i * (height.max(1) + gap),
                width,
                height: height.max(1),
            });
        }
    }
    PaneGrid { density, panes }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChatPaneLayout {
    pub(crate) pane: Area,
    pub(crate) title: Area,
    pub(crate) waiting: Option<Area>,
    pub(crate) transcript: Area,
}

pub(crate) fn chat_pane_layout(pane: Area, density: PaneDensity, waiting: bool) -> ChatPaneLayout {
    let title = Area {
        x: pane.x,
        y: pane.y,
        width: pane.width,
        height: density.title_height().min(pane.height),
    };
    let waiting = waiting.then(|| Area {
        x: pane.x,
        y: title.y + title.height,
        width: pane.width,
        height: density
            .waiting_height()
            .min((pane.height - title.height).max(0)),
    });
    let top = waiting.map_or(title.y + title.height, |strip| strip.y + strip.height);
    ChatPaneLayout {
        pane,
        title,
        waiting,
        transcript: Area {
            x: pane.x,
            y: top,
            width: pane.width,
            height: (pane.y + pane.height - top).max(0),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChatPaneView {
    pub(crate) chat: usize,
    pub(crate) layout: ChatPaneLayout,
    pub(crate) wants_attention: bool,
    pub(crate) thinking: Option<u64>,
}

pub(crate) struct MultiChatView<'a> {
    pub(crate) density: PaneDensity,
    pub(crate) panes: Vec<ChatPaneView>,
    /// The one message field's draft, which belongs to none of the chats.
    pub(crate) broadcast: &'a Chat,
    pub(crate) busy: bool,
    pub(crate) placeholder: String,
    /// Whether the row of model buttons over the field can act, which it can
    /// while any selected mixed chat is waiting for a turn.
    pub(crate) handover_offered: bool,
    /// The pane whose title the pointer rests on, which is drawn lit because
    /// a press there opens that chat alone.
    pub(crate) hovered_title: Option<usize>,
}

/// Synthesizes the virtual window geometry `layout_transcript` expects so a pane's band maps to its
/// transcript area with the unrendered message field and handover row positioned just below it;
/// must be computed under `with_pane_density`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PaneTranscriptGeometry {
    pub(crate) sidebar: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) content_top: i32,
    pub(crate) rows: i32,
}

pub(crate) fn pane_transcript_geometry(band: Area, mixed: bool) -> PaneTranscriptGeometry {
    let inset = spaced(8);
    let bottom = band.y + band.height - inset;
    let height = bottom
        .saturating_add(TRANSCRIPT_BOTTOM_GAP)
        .saturating_add(input_area_height())
        .saturating_add(if mixed { handover_band() } else { 0 });
    PaneTranscriptGeometry {
        sidebar: band.x,
        width: band.x + band.width,
        height,
        content_top: band.y + inset,
        rows: 1,
    }
}

/// Applies a pane's font and spacing density to `draw`; layout, rendering, and hit-testing must all
/// run inside this so pointer hits match drawn geometry.
pub(crate) fn with_pane_density<T>(density: PaneDensity, draw: impl FnOnce() -> T) -> T {
    if density == PaneDensity::Normal {
        return with_transcript_density(density.spacing_percent(), density.folds(), draw);
    }
    struct Restore(Option<seeddesk_ui::appearance::Snapshot>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(saved) = self.0.take() {
                seeddesk_ui::appearance::adopt(saved);
            }
        }
    }
    let saved = seeddesk_ui::appearance::current();
    let mut scaled = saved.clone();
    scaled.preferences.text_size = seeddesk_ui::appearance::TextSize::from_percent(
        saved.preferences.text_size.percent() * density.text_percent() / 100,
    );
    seeddesk_ui::appearance::adopt(scaled);
    let _restore = Restore(Some(saved));
    with_transcript_density(density.spacing_percent(), density.folds(), draw)
}

pub(crate) fn selected_chats_header_text(count: usize) -> String {
    format!("{count} chats selected")
}

const PANE_ATTENTION_BORDER_WIDTH: i32 = 2;
/// What the strip under a waiting pane's title says. The question or the
/// trusted card waiting in that chat is answered where the chat is open on
/// its own, which a press on the strip or the title does.
pub(crate) const PANE_WAITING_LABEL: &str = "Waiting for you · open this chat to answer";

pub(crate) fn render_chat_panes(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    view: &MutatorView,
    multi: &MultiChatView,
    caret_visible: bool,
) {
    let rows = render_draft(
        canvas,
        view.sidebar_width,
        width,
        height,
        font,
        multi.broadcast,
        view.dragged_field_rows,
        &multi.placeholder,
        view.focused && !multi.busy,
        caret_visible && !multi.busy,
        multi.handover_offered && !multi.busy,
        &crate::handover_models(
            &view.settings.enabled_providers,
            view.security_offer,
            multi.broadcast.holds_the_turn(),
        ),
        false,
    );
    if multi.busy {
        let theme = mutator_theme();
        let field = crate::message_field_area(view.sidebar_width, width, height, rows);
        draw_text(
            canvas,
            font,
            field.x + 8,
            field.y + field.height - 4,
            "Saving opening…",
            11.0,
            theme.color(theme.palette().transcript.layout_note),
        );
    }
    for pane in &multi.panes {
        render_chat_pane(
            canvas,
            font,
            view,
            multi.density,
            pane,
            multi.hovered_title == Some(pane.chat),
        );
    }
}

fn render_chat_pane(
    canvas: &mut Canvas<'_>,
    font: &Font,
    view: &MutatorView,
    density: PaneDensity,
    pane: &ChatPaneView,
    title_hovered: bool,
) {
    let entry = &view.chats[pane.chat];
    let area = pane.layout.pane;
    let inset = if pane.wants_attention {
        PANE_ATTENTION_BORDER_WIDTH
    } else {
        1
    };
    skins::on(canvas).card(
        area,
        &looks::window::pane(pane.wants_attention, inset),
        State::REST.attention(pane.wants_attention),
    );
    let title = pane.layout.title;
    skins::on(canvas).title_bar(
        Area {
            x: title.x + inset,
            y: title.y + inset,
            width: title.width - inset * 2,
            height: title.height - inset,
        },
        &looks::window::pane_title(title_hovered, inset),
        &[],
    );
    let size = density.title_text_size();
    let baseline = title.y + title.height / 2 + (size * 0.36).round() as i32;
    let disc = (size * 0.32).round().max(3.0) as i32;
    let (_, status_color) = entry.status_line(view.now_unix_ms);
    let disc_x = title.x + seeddesk_ui::appearance::metric(12);
    rounded_rect(
        canvas,
        disc_x - disc,
        title.y + title.height / 2 - disc,
        disc * 2,
        disc * 2,
        disc,
        status_color,
    );
    let model = entry.chat.agent.label();
    let model_size = size * 0.9;
    let model_width = text_width(font, model, model_size).ceil() as i32;
    let right = title.x + title.width - seeddesk_ui::appearance::metric(10);
    let text_left = disc_x + disc + seeddesk_ui::appearance::metric(8);
    let model_left = (right - model_width).max(text_left);
    let name_room = (model_left - seeddesk_ui::appearance::metric(10) - text_left).max(0);
    let theme = mutator_theme();
    let palette = &theme.palette().window;
    draw_fitted_text(
        canvas,
        font,
        text_left,
        baseline,
        &entry.chat.title(),
        name_room,
        size,
        theme.color(palette.pane_title),
    );
    if model_left + model_width <= right && name_room > 0 {
        draw_text(
            canvas,
            font,
            model_left,
            baseline,
            model,
            model_size,
            entry.chat.agent.accent(),
        );
    }
    if let Some(strip) = pane.layout.waiting {
        fill_rect(
            canvas,
            strip.x + inset,
            strip.y,
            strip.width - inset * 2,
            strip.height,
            theme.color(palette.pane_waiting_fill),
        );
        let strip_size = size * 0.92;
        draw_fitted_text(
            canvas,
            font,
            text_left,
            strip.y + strip.height / 2 + (strip_size * 0.36).round() as i32,
            PANE_WAITING_LABEL,
            (strip.width - (text_left - strip.x) * 2).max(0),
            strip_size,
            theme.color(palette.pane_waiting_text),
        );
    }
    let band = chat_pane_band(pane);
    with_pane_density(density, || {
        let geometry = pane_transcript_geometry(band, entry.chat.agent.is_mixed());
        render_transcript(
            canvas,
            geometry.sidebar,
            geometry.width,
            geometry.height,
            font,
            &entry.chat,
            &[],
            None,
            geometry.content_top,
            geometry.rows,
            pane.thinking,
            chat_background_tasks_block(entry),
            TranscriptHover {
                jump: None,
                mark: None,
                inlay: None,
                code_copy: CodeCopyView::default(),
            },
            None,
            false,
            // A pane is read beside the open conversation, which alone
            // offers the opening's controls.
            &[],
        );
    });
}

/// The band a pane's conversation is laid out in: its transcript area, less
/// the border every pane draws round itself.
pub(crate) fn chat_pane_band(pane: &ChatPaneView) -> Area {
    let inset = if pane.wants_attention {
        PANE_ATTENTION_BORDER_WIDTH
    } else {
        1
    };
    Area {
        x: pane.layout.transcript.x + inset,
        y: pane.layout.transcript.y,
        width: pane.layout.transcript.width - inset * 2,
        height: pane.layout.transcript.height - inset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message_text_size;
    use crate::transcript_band;

    fn column(width: i32, height: i32) -> Area {
        Area {
            x: 300,
            y: 150,
            width,
            height,
        }
    }

    fn assert_inside(grid: &PaneGrid, area: Area) {
        for pane in &grid.panes {
            assert!(pane.width > 0 && pane.height > 0, "{pane:?}");
            assert!(
                pane.x >= area.x && pane.x + pane.width <= area.x + area.width,
                "{pane:?}"
            );
            assert!(
                pane.y >= area.y && pane.y + pane.height <= area.y + area.height,
                "{pane:?}"
            );
        }
        for (index, first) in grid.panes.iter().enumerate() {
            for second in &grid.panes[index + 1..] {
                let apart = first.x + first.width <= second.x
                    || second.x + second.width <= first.x
                    || first.y + first.height <= second.y
                    || second.y + second.height <= first.y;
                assert!(apart, "{first:?} overlaps {second:?}");
            }
        }
    }

    #[test]
    fn a_few_chats_stand_side_by_side_at_the_ordinary_size() {
        let area = column(1700, 1000);
        let grid = chat_pane_grid(area, 2);
        assert_eq!(grid.density, PaneDensity::Normal);
        assert_eq!(grid.panes.len(), 2);
        assert_eq!(
            grid.panes[0].y, grid.panes[1].y,
            "two chats stand beside each other"
        );
        assert_inside(&grid, area);
        let grid = chat_pane_grid(area, 4);
        assert_eq!(grid.density, PaneDensity::Normal);
        assert_eq!(
            grid.panes
                .iter()
                .map(|pane| pane.y)
                .collect::<BTreeSet<_>>()
                .len(),
            2,
            "four chats make two rows of two"
        );
        assert_inside(&grid, area);
    }

    #[test]
    fn a_short_last_row_spreads_over_the_whole_width() {
        let area = column(1700, 1000);
        let grid = chat_pane_grid(area, 3);
        assert_eq!(grid.panes.len(), 3);
        let last = grid.panes[2];
        let first = grid.panes[0];
        if last.y != first.y {
            assert!(
                last.width > first.width,
                "the lone last pane takes the whole row"
            );
        }
        assert_inside(&grid, area);
    }

    #[test]
    fn many_chats_give_up_spacing_and_text_size_but_are_all_shown() {
        let area = column(1700, 1000);
        let mut previous = PaneDensity::Normal;
        for count in 1..=40 {
            let grid = chat_pane_grid(area, count);
            assert_eq!(grid.panes.len(), count, "every selected chat is shown");
            assert!(grid.density >= previous, "more chats never draw roomier");
            previous = grid.density;
            assert_inside(&grid, area);
        }
        assert_eq!(chat_pane_grid(area, 16).density, PaneDensity::Dense);
        let tiny = column(200, 100);
        let grid = chat_pane_grid(tiny, 12);
        assert_eq!(grid.panes.len(), 12);
        assert_eq!(grid.density, PaneDensity::Dense);
    }

    #[test]
    fn a_pane_band_ends_exactly_at_the_pane() {
        for mixed in [false, true] {
            let band = Area {
                x: 400,
                y: 300,
                width: 500,
                height: 260,
            };
            let geometry = pane_transcript_geometry(band, mixed);
            let (top, bottom) =
                transcript_band(geometry.height, geometry.content_top, mixed, geometry.rows);
            assert_eq!(top, band.y + spaced(8));
            assert_eq!(bottom, band.y + band.height - spaced(8));
            assert_eq!((geometry.sidebar, geometry.width), (400, 900));
        }
    }

    #[test]
    fn a_pane_density_is_in_effect_only_while_its_pane_draws() {
        let ordinary = message_text_size();
        let dense = with_pane_density(PaneDensity::Dense, message_text_size);
        assert!(dense < ordinary, "{dense} < {ordinary}");
        assert_eq!(
            message_text_size(),
            ordinary,
            "the person's own size comes back"
        );
        let spaced_inside = with_pane_density(PaneDensity::Dense, || spaced(100));
        assert_eq!(spaced_inside, 45);
        assert_eq!(spaced(100), 100);
    }

    #[test]
    fn a_waiting_chat_gives_its_strip_room_under_the_title() {
        let pane = Area {
            x: 0,
            y: 0,
            width: 400,
            height: 300,
        };
        let quiet = chat_pane_layout(pane, PaneDensity::Normal, false);
        assert_eq!(quiet.waiting, None);
        assert_eq!(quiet.transcript.y, quiet.title.height);
        let waiting = chat_pane_layout(pane, PaneDensity::Normal, true);
        let strip = waiting.waiting.expect("a waiting chat shows its strip");
        assert_eq!(strip.y, waiting.title.height);
        assert_eq!(waiting.transcript.y, strip.y + strip.height);
        assert_eq!(
            waiting.transcript.y + waiting.transcript.height,
            pane.y + pane.height
        );
    }
}
