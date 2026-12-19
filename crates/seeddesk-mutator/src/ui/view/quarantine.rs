//! Agent-unwritable Quarantine card above the conversation; details scroll inside the card so long
//! file lists never push the conversation off-screen, using palette pairs enforced by the
//! readability checker across all shipped themes.

use super::*;
use seeddesk_ui::appearance::metric;

/// How far inside the content column the card stands, as the plan card does,
/// and the clear space above and below it.
pub(crate) const QUARANTINE_CARD_INSET: i32 = 16;
const QUARANTINE_CARD_TOP_GAP: i32 = 6;
const QUARANTINE_CARD_BOTTOM_GAP: i32 = 6;
const QUARANTINE_CARD_PADDING: i32 = 8;
const QUARANTINE_CARD_TEXT_INSET: i32 = 12;
const QUARANTINE_DETAILS_SHARE: f32 = 0.45;
/// The fewest detail rows an opened card shows, however short the window.
const QUARANTINE_DETAILS_MIN_ROWS: usize = 3;
const QUARANTINE_DETAIL_INDENT: i32 = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuarantineTone {
    Plain,
    Dim,
    Heading,
    Alarm,
    Advisory,
    Good,
    Caution,
}

impl QuarantineTone {
    fn text_color(self, theme: &MutatorTheme) -> Color {
        let palette = theme.palette();
        theme.color(match self {
            Self::Plain => palette.plan.text,
            Self::Dim => palette.plan.dim,
            Self::Heading => palette.plan.heading,
            Self::Alarm => palette.header.notice_text,
            Self::Advisory => palette.header.candidate_advisory_label,
            Self::Good => palette.status.landed,
            Self::Caution => palette.status.attention,
        })
    }

    fn fill(self, theme: &MutatorTheme) -> Option<Color> {
        let palette = &theme.palette().header;
        match self {
            Self::Alarm => Some(theme.color(palette.notice)),
            Self::Advisory => Some(theme.color(palette.candidate_advisory)),
            _ => None,
        }
    }
}

/// Warning band: bold headline, optional single-line specific, and full wrapped text that must
/// remain readable before approval, led by fitting names via quarantine_fitting_names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuarantineBanner {
    pub(crate) tone: QuarantineTone,
    pub(crate) headline: String,
    pub(crate) specific: Option<String>,
    pub(crate) names: Vec<String>,
    pub(crate) in_full: Vec<String>,
}

const QUARANTINE_NAME_LINES: usize = 3;

/// As many of `names` as [`QUARANTINE_NAME_LINES`] lines `room` pixels wide
/// hold, each whole, and how many more there are in what `more` says of them.
pub(crate) fn quarantine_fitting_names(
    font: &Font,
    names: &[String],
    room: i32,
    more: impl Fn(usize) -> String,
) -> String {
    let text = |named: usize| {
        let mut shown = names[..named].join(", ");
        if named < names.len() {
            if named > 0 {
                shown.push_str(", ");
            }
            shown.push_str(&more(names.len() - named));
        }
        shown
    };
    let theme = mutator_theme();
    let detail_size = theme.text(theme.typography().plan.detail);
    let mut fitting = text(0);
    for named in 1..=names.len() {
        let next = text(named);
        // One line more than the last had room for, at most: the first that
        // does not fit ends it, unless it is the last and takes none after.
        if wrap_text(font, &next, room.max(1), detail_size).len() > QUARANTINE_NAME_LINES {
            break;
        }
        fitting = next;
    }
    fitting
}

pub(crate) fn quarantine_card_text_width(sidebar: i32, width: i32) -> i32 {
    (width - sidebar - QUARANTINE_CARD_INSET * 2 - QUARANTINE_CARD_TEXT_INSET * 2).max(1)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuarantineDetail {
    pub(crate) tone: QuarantineTone,
    pub(crate) level: u8,
    pub(crate) text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuarantineApproveModel {
    pub(crate) label: String,
    /// Whether a press may act now: not while one is being recorded, and not
    /// once the commit is approved.
    pub(crate) enabled: bool,
    /// What the last press did, and how it reads. Only a refusal or failure
    /// takes the notice band's colours.
    pub(crate) outcome: Option<(String, QuarantineTone)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuarantineCardModel {
    pub(crate) badge: String,
    pub(crate) title: String,
    pub(crate) risk: Option<(String, QuarantineTone)>,
    pub(crate) facts: String,
    /// A short read-only note at the end of the second row for an External
    /// repository.
    pub(crate) read_note: Option<(String, QuarantineTone)>,
    pub(crate) banners: Vec<QuarantineBanner>,
    /// The approval press, on an External repository review only.
    pub(crate) approve: Option<QuarantineApproveModel>,
    pub(crate) details: Vec<QuarantineDetail>,
    pub(crate) toggle: String,
    pub(crate) expanded: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuarantinePiece {
    pub(crate) x: i32,
    pub(crate) width: i32,
    pub(crate) text: String,
    pub(crate) tone: QuarantineTone,
    pub(crate) size: f32,
    pub(crate) bold: bool,
    pub(crate) pill: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuarantineRow {
    pub(crate) baseline: i32,
    pub(crate) band: Option<(Area, QuarantineTone)>,
    pub(crate) pieces: Vec<QuarantinePiece>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QuarantineCardHover {
    pub(crate) toggle: bool,
    pub(crate) approve: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuarantineCardLayout {
    pub(crate) card: Area,
    /// The height the card takes off the top of the conversation, gaps
    /// included.
    pub(crate) band: i32,
    pub(crate) rows: Vec<QuarantineRow>,
    pub(crate) toggle: Area,
    pub(crate) toggle_label: String,
    pub(crate) approve: Option<Area>,
    pub(crate) approve_label: String,
    pub(crate) approve_enabled: bool,
    /// The opened details' viewport, where the wheel scrolls them.
    pub(crate) details: Option<Area>,
    pub(crate) scrollbar: Option<Scrollbar>,
    pub(crate) detail_rows: usize,
    pub(crate) detail_first: usize,
    pub(crate) detail_visible: usize,
}

fn row_height() -> i32 {
    metric(20)
}
fn band_row_height() -> i32 {
    metric(22)
}

/// Always reserve the scrollbar gutter so rows never rewrap when a thumb appears.
pub(crate) fn quarantine_card_text_room(sidebar: i32, width: i32) -> i32 {
    (width
        - sidebar
        - QUARANTINE_CARD_INSET * 2
        - QUARANTINE_CARD_TEXT_INSET * 2
        - scrollbar_width()
        - metric(10))
    .max(1)
}

pub(crate) fn quarantine_detail_rows(
    font: &Font,
    details: &[QuarantineDetail],
    room: i32,
) -> Vec<(QuarantineTone, u8, String)> {
    let theme = mutator_theme();
    let typography = &theme.typography().plan;
    let text_size = theme.text(typography.text);
    let detail_size = theme.text(typography.detail);
    let mut rows = Vec::new();
    for detail in details {
        let indent = i32::from(detail.level) * QUARANTINE_DETAIL_INDENT;
        let size = if detail.tone == QuarantineTone::Heading {
            text_size
        } else {
            detail_size
        };
        for line in wrap_text(font, &detail.text, (room - indent).max(1), size) {
            rows.push((detail.tone, detail.level, line));
        }
    }
    rows
}

/// Lay the card out at `top`, across the content column of a window `width`
/// wide whose sidebar is `sidebar` wide, with `room` pixels under `top` for
/// the card and the conversation together. `detail_rows` are the details
/// already wrapped ([`quarantine_detail_rows`]) and `scroll` the first of
/// them the person scrolled to.
#[allow(clippy::too_many_arguments)]
pub(crate) fn quarantine_card_layout(
    font: &Font,
    model: &QuarantineCardModel,
    detail_rows: &[(QuarantineTone, u8, String)],
    sidebar: i32,
    width: i32,
    top: i32,
    room: i32,
    scroll: usize,
) -> QuarantineCardLayout {
    let theme = mutator_theme();
    let typography = &theme.typography().plan;
    let heading_size = theme.text(typography.heading);
    let text_size = theme.text(typography.text);
    let detail_size = theme.text(typography.detail);
    let card_x = sidebar + QUARANTINE_CARD_INSET;
    let card_width = (width - sidebar - QUARANTINE_CARD_INSET * 2).max(1);
    let text_left = card_x + QUARANTINE_CARD_TEXT_INSET;
    let text_right = card_x + card_width - QUARANTINE_CARD_TEXT_INSET;
    let card_top = top + QUARANTINE_CARD_TOP_GAP;
    let mut y = card_top + QUARANTINE_CARD_PADDING;
    let mut rows = Vec::new();
    let measure = |text: &str, size: f32, bold: bool| -> i32 {
        let face = if bold { font.heading() } else { font };
        text_width(face, text, size).ceil() as i32
    };
    let pill_padding = metric(7);

    let toggle_width = measure(&model.toggle, text_size, false) + metric(26);
    let toggle = Area {
        x: (text_right - toggle_width).max(text_left),
        y: y + metric(1),
        width: toggle_width.min(text_right - text_left).max(1),
        height: row_height(),
    };
    let baseline = y + metric(15);
    let mut pieces = Vec::new();
    let badge_width = measure(&model.badge, heading_size, true) + pill_padding * 2;
    pieces.push(QuarantinePiece {
        x: text_left,
        width: badge_width,
        text: model.badge.clone(),
        tone: QuarantineTone::Alarm,
        size: heading_size,
        bold: true,
        pill: true,
    });
    let title_left = text_left + badge_width + metric(10);
    pieces.push(QuarantinePiece {
        x: title_left,
        width: (toggle.x - metric(10) - title_left).max(0),
        text: model.title.clone(),
        tone: QuarantineTone::Plain,
        size: heading_size,
        bold: true,
        pill: false,
    });
    rows.push(QuarantineRow {
        baseline,
        band: None,
        pieces,
    });
    y += band_row_height() + metric(4);

    let baseline = y + metric(14);
    let mut pieces = Vec::new();
    let mut x = text_left;
    if let Some((risk, tone)) = &model.risk {
        let width = measure(risk, detail_size, true) + pill_padding * 2;
        pieces.push(QuarantinePiece {
            x,
            width,
            text: risk.clone(),
            tone: *tone,
            size: detail_size,
            bold: true,
            pill: tone.fill(&theme).is_some(),
        });
        x += width + metric(10);
    }
    let read_note_width = model
        .read_note
        .as_ref()
        .map_or(0, |(text, _)| measure(text, detail_size, true));
    let facts_right = if read_note_width > 0 {
        (text_right - read_note_width - metric(12)).max(x)
    } else {
        text_right
    };
    pieces.push(QuarantinePiece {
        x,
        width: (facts_right - x).max(0),
        text: model.facts.clone(),
        tone: QuarantineTone::Dim,
        size: detail_size,
        bold: false,
        pill: false,
    });
    if let Some((text, tone)) = &model.read_note {
        pieces.push(QuarantinePiece {
            x: (text_right - read_note_width).max(x),
            width: read_note_width.min(text_right - x).max(0),
            text: text.clone(),
            tone: *tone,
            size: detail_size,
            bold: true,
            pill: false,
        });
    }
    rows.push(QuarantineRow {
        baseline,
        band: None,
        pieces,
    });
    y += row_height() + metric(4);

    for banner in &model.banners {
        let under: Vec<String> = banner
            .specific
            .iter()
            .cloned()
            .chain(banner.in_full.iter().flat_map(|text| {
                wrap_text(font, text, (text_right - text_left).max(1), detail_size)
            }))
            .collect();
        // What is read in full is set as closely as the details are.
        let line = if banner.in_full.is_empty() {
            band_row_height()
        } else {
            row_height() - metric(3)
        };
        let height = band_row_height() + line * under.len() as i32 + metric(4);
        let band = Area {
            x: card_x + metric(6),
            y,
            width: (card_width - metric(12)).max(1),
            height,
        };
        rows.push(QuarantineRow {
            baseline: y + metric(16),
            band: Some((band, banner.tone)),
            pieces: vec![QuarantinePiece {
                x: text_left,
                width: (text_right - text_left).max(0),
                text: banner.headline.clone(),
                tone: banner.tone,
                size: text_size,
                bold: true,
                pill: false,
            }],
        });
        for (index, text) in under.into_iter().enumerate() {
            rows.push(QuarantineRow {
                baseline: y + band_row_height() + line * index as i32 + metric(15),
                band: None,
                pieces: vec![QuarantinePiece {
                    x: text_left,
                    width: (text_right - text_left).max(0),
                    text,
                    tone: banner.tone,
                    size: detail_size,
                    bold: false,
                    pill: false,
                }],
            });
        }
        y += height + metric(4);
    }

    let approve = model.approve.as_ref().map(|approve| {
        let area = Area {
            x: text_left,
            y: y + metric(2),
            width: (measure(&approve.label, text_size, true) + metric(24))
                .min(text_right - text_left)
                .max(1),
            height: band_row_height(),
        };
        y = area.y + area.height + metric(6);
        if let Some((text, tone)) = &approve.outcome {
            let banded = tone.fill(&theme).is_some();
            let lines = wrap_text(font, text, (text_right - text_left).max(1), text_size);
            let height = band_row_height() * lines.len().max(1) as i32 + metric(4);
            for (index, line) in lines.into_iter().enumerate() {
                rows.push(QuarantineRow {
                    baseline: y + metric(16) + band_row_height() * index as i32,
                    band: (banded && index == 0).then(|| {
                        (
                            Area {
                                x: card_x + metric(6),
                                y,
                                width: (card_width - metric(12)).max(1),
                                height,
                            },
                            *tone,
                        )
                    }),
                    pieces: vec![QuarantinePiece {
                        x: text_left,
                        width: (text_right - text_left).max(0),
                        text: line,
                        tone: *tone,
                        size: text_size,
                        bold: banded,
                        pill: false,
                    }],
                });
            }
            y += height + metric(4);
        }
        area
    });

    let (details, scrollbar, detail_first, detail_visible) = if model.expanded {
        let line = row_height() - metric(3);
        let budget = ((room as f32 * QUARANTINE_DETAILS_SHARE) as i32 - (y - top)).max(0);
        let fits = usize::try_from(budget / line.max(1)).unwrap_or(0);
        let visible = detail_rows
            .len()
            .min(fits.max(QUARANTINE_DETAILS_MIN_ROWS))
            .max(1);
        let first = scroll.min(detail_rows.len().saturating_sub(visible));
        let viewport = Area {
            x: card_x,
            y: y + metric(2),
            width: card_width,
            height: line * visible as i32 + metric(4),
        };
        let bar = Scrollbar {
            x: card_x + card_width - scrollbar_width() - metric(4),
            track_top: viewport.y,
            track_height: viewport.height,
            total: i64::try_from(detail_rows.len()).unwrap_or(i64::MAX),
            visible: i64::try_from(visible).unwrap_or(i64::MAX),
            offset: i64::try_from(first).unwrap_or(i64::MAX),
        };
        let detail_right = bar.x - metric(6);
        for (offset, (tone, level, text)) in
            detail_rows.iter().skip(first).take(visible).enumerate()
        {
            let left = text_left + i32::from(*level) * QUARANTINE_DETAIL_INDENT;
            let heading = *tone == QuarantineTone::Heading;
            rows.push(QuarantineRow {
                baseline: viewport.y + metric(13) + line * offset as i32,
                band: None,
                pieces: vec![QuarantinePiece {
                    x: left,
                    width: (detail_right - left).max(0),
                    text: text.clone(),
                    tone: *tone,
                    size: if heading { text_size } else { detail_size },
                    bold: heading,
                    pill: false,
                }],
            });
        }
        y = viewport.y + viewport.height;
        (
            Some(viewport),
            (detail_rows.len() > visible).then_some(bar),
            first,
            visible,
        )
    } else {
        (None, None, 0, 0)
    };
    let card_height = y + QUARANTINE_CARD_PADDING - card_top;
    QuarantineCardLayout {
        card: Area {
            x: card_x,
            y: card_top,
            width: card_width,
            height: card_height,
        },
        band: QUARANTINE_CARD_TOP_GAP + card_height + QUARANTINE_CARD_BOTTOM_GAP,
        rows,
        toggle,
        toggle_label: model.toggle.clone(),
        approve,
        approve_label: model
            .approve
            .as_ref()
            .map_or_else(String::new, |approve| approve.label.clone()),
        approve_enabled: model
            .approve
            .as_ref()
            .is_some_and(|approve| approve.enabled),
        details,
        scrollbar,
        detail_rows: detail_rows.len(),
        detail_first,
        detail_visible,
    }
}

pub(crate) fn render_quarantine_card(
    canvas: &mut Canvas<'_>,
    font: &Font,
    layout: &QuarantineCardLayout,
    hover: QuarantineCardHover,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let text_size = theme.text(theme.typography().plan.text);
    let heading_color = theme.color(palette.plan.heading);
    skins::on(canvas).card(
        layout.card,
        &looks::plan::card(theme.color(palette.plan.card)),
        State::REST,
    );
    // A stripe down the card's leading edge in the notice band's red, so the
    // card is never mistaken for the plan card it stands beside.
    rounded_rect(
        canvas,
        layout.card.x,
        layout.card.y,
        metric(4),
        layout.card.height,
        metric(2),
        theme.color(palette.header.notice),
    );
    skins::on(canvas).button(
        layout.toggle,
        &looks::plan::header(),
        State::REST.hovered(hover.toggle),
    );
    let chevron_x = layout.toggle.x + layout.toggle.width - metric(14);
    draw_chevron(
        canvas,
        chevron_x,
        layout.toggle.y + layout.toggle.height / 2,
        layout.details.is_some(),
        heading_color,
        layout.toggle.y,
        layout.toggle.y + layout.toggle.height,
    );
    draw_fitted_text(
        canvas,
        font,
        layout.toggle.x + metric(8),
        layout.toggle.y + metric(14),
        &layout.toggle_label,
        (chevron_x - layout.toggle.x - metric(12)).max(1),
        text_size,
        heading_color,
    );
    if let Some(area) = layout.approve {
        let face = font.heading();
        let label = fit_text_prefix(
            face,
            &layout.approve_label,
            (area.width - metric(12)).max(1),
            text_size,
        );
        draw_skinned_button(
            canvas,
            face,
            area,
            &looks::plan::header(),
            State::REST
                .hovered(hover.approve && layout.approve_enabled)
                .disabled(!layout.approve_enabled),
            area.y + metric(16),
            &label,
            text_size,
            if layout.approve_enabled {
                heading_color
            } else {
                theme.color(palette.plan.dim)
            },
        );
    }
    for row in &layout.rows {
        if let Some((band, tone)) = row.band {
            if let Some(fill) = tone.fill(&theme) {
                rounded_rect(
                    canvas,
                    band.x,
                    band.y,
                    band.width,
                    band.height,
                    metric(4),
                    fill,
                );
            }
        }
        for piece in &row.pieces {
            if piece.width <= 0 || piece.text.is_empty() {
                continue;
            }
            let face = if piece.bold { font.heading() } else { font };
            let color = piece.tone.text_color(&theme);
            if piece.pill {
                if let Some(fill) = piece.tone.fill(&theme) {
                    let height = metric(18);
                    rounded_rect(
                        canvas,
                        piece.x,
                        row.baseline - metric(13),
                        piece.width,
                        height,
                        height / 2,
                        fill,
                    );
                }
                draw_centered_text(
                    canvas,
                    face,
                    piece.x + piece.width / 2,
                    row.baseline,
                    &piece.text,
                    piece.size,
                    color,
                );
                continue;
            }
            draw_fitted_text(
                canvas,
                face,
                piece.x,
                row.baseline,
                &piece.text,
                piece.width,
                piece.size,
                color,
            );
        }
    }
    if let Some(bar) = layout.scrollbar {
        draw_scrollbar(canvas, bar);
    }
}

/// What a press at `position` reaches on the card, if anything: its details
/// control, its approval press, or the details' scrollbar. Everything else
/// on the card is text, which a plain drag selects.
pub(crate) fn quarantine_card_target(
    layout: &QuarantineCardLayout,
    position: (f64, f64),
) -> Option<ClickTarget> {
    let (x, y) = position;
    if layout.toggle.contains(x, y) {
        return Some(ClickTarget::QuarantineDetails);
    }
    if layout.approve.is_some_and(|area| area.contains(x, y)) {
        return Some(ClickTarget::QuarantineApprove);
    }
    if layout
        .scrollbar
        .is_some_and(|bar| bar.press(position).is_some())
    {
        return Some(ClickTarget::Scrollbar(ScrollBand::QuarantineDetails));
    }
    None
}

/// Controls are appended later by hit-testing so they sit on the card rather than a text line.
pub(crate) fn quarantine_card_widget_nodes(
    layout: &QuarantineCardLayout,
    position: (f64, f64),
) -> Vec<WidgetNode> {
    let (x, y) = position;
    if !layout.card.contains(x, y) {
        return Vec::new();
    }
    let mut nodes = vec![mutator_widget_node(
        "Quarantine card",
        "panel",
        false,
        layout.card,
        vec![widget_source!(Definition), widget_source!(Draw)],
    )];
    if quarantine_card_target(layout, position).is_some() {
        return nodes;
    }
    // A band holds its headline's row and the rows under it it was made
    // tall enough for: it is named by its headline, an alarm's as an alert.
    if let Some((band, tone, headline)) = layout.rows.iter().find_map(|row| {
        let (band, tone) = row.band?;
        let headline = row.pieces.first()?;
        band.contains(x, y)
            .then_some((band, tone, headline.text.as_str()))
    }) {
        nodes.push(mutator_widget_node(
            headline,
            if tone == QuarantineTone::Alarm {
                "alert"
            } else {
                "note"
            },
            false,
            band,
            vec![widget_source!(Definition), widget_source!(Draw)],
        ));
    }
    // A line stands where the painter draws it: from a pill's top, which
    // sits above the baseline by as much as its text rises, down by a pill's
    // height, across the room the piece was given.
    if let Some((area, text)) = layout.rows.iter().find_map(|row| {
        row.pieces.iter().find_map(|piece| {
            let area = Area {
                x: piece.x,
                y: row.baseline - metric(13),
                width: piece.width,
                height: metric(18),
            };
            (piece.width > 0 && !piece.text.is_empty() && area.contains(x, y))
                .then_some((area, piece.text.as_str()))
        })
    }) {
        nodes.push(mutator_widget_node(
            text,
            "text",
            false,
            area,
            vec![widget_source!(Definition), widget_source!(Draw)],
        ));
    }
    nodes
}
