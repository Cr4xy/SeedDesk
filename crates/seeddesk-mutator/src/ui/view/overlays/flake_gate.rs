use super::*;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};

/// The panel is deliberately live so readers never decide from stale state; pressing a control
/// raises a sign-off card that freezes the exact named tests and refuses if any changed underneath.
const FLAKE_GATE_CARD_MAX_WIDTH: i32 = 860;
const FLAKE_GATE_CARD_MAX_HEIGHT: i32 = 620;
const FLAKE_GATE_MARGIN: i32 = 24;
const FLAKE_GATE_PADDING: i32 = 18;
pub(crate) const FLAKE_GATE_WHEEL_ROWS: i32 = 3;
pub(crate) const FLAKE_GATE_PAGE_ROWS: i32 = 6;

/// One chat's open Flake Gate panel. What it shows is read live; this is only
/// where the reader is in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FlakeGatePanel {
    /// The chat the panel was opened on. The panel closes rather than
    /// following the reader to another chat's tests.
    pub(crate) chat: String,
    pub(crate) scroll: usize,
    /// The row the keyboard is on, counted over the drawn rows including the
    /// headings, so moving through the list reads the same as looking at it.
    pub(crate) highlighted: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlakeGateRow {
    Section(FlakeGateSection),
    /// One test, as a position in the projection's own list.
    Check(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlakeGateSection {
    Remaining(usize),
    Established(usize),
}

impl FlakeGateSection {
    fn text(self) -> String {
        match self {
            Self::Remaining(count) => panel_format("p0815", &[("count", &format!("{}", count))]),
            Self::Established(count) => panel_format("p0816", &[("count", &format!("{}", count))]),
        }
    }
}

/// The rows the panel draws for this projection: everything still owed
/// first, because that is what the authoritative gate is waiting for, and
/// what has been settled after it.
pub(crate) fn flake_gate_rows(gate: &FlakeGateWire) -> Vec<FlakeGateRow> {
    let remaining: Vec<usize> = gate
        .checks
        .iter()
        .enumerate()
        .filter(|(_, check)| check.standing.remaining())
        .map(|(index, _)| index)
        .collect();
    let established: Vec<usize> = gate
        .checks
        .iter()
        .enumerate()
        .filter(|(_, check)| check.standing.established())
        .map(|(index, _)| index)
        .collect();
    let mut rows = Vec::new();
    if !remaining.is_empty() {
        rows.push(FlakeGateRow::Section(FlakeGateSection::Remaining(
            gate.remaining(),
        )));
        rows.extend(remaining.into_iter().map(FlakeGateRow::Check));
    }
    if !established.is_empty() {
        rows.push(FlakeGateRow::Section(FlakeGateSection::Established(
            established.len(),
        )));
        rows.extend(established.into_iter().map(FlakeGateRow::Check));
    }
    rows
}

pub(crate) fn flake_gate_subtitle(gate: &FlakeGateWire) -> String {
    let required = gate.required_repetitions;
    let remaining = gate.remaining();
    let mut subtitle = if remaining == 0 {
        panel_format("p0817", &[("required", &format!("{}", required))])
    } else if remaining == 1 {
        panel_format("p0818", &[("required", &format!("{}", required))])
    } else {
        panel_format(
            "p0819",
            &[
                ("remaining", &format!("{}", remaining)),
                ("required", &format!("{}", required)),
            ],
        )
    };
    if gate.omitted > 0 {
        subtitle = crate::ui::view::panels_localization::plural(
            "permissions.flake_omitted",
            gate.omitted as u64,
            &[
                ("subtitle", &subtitle),
                ("count", &gate.omitted.to_string()),
            ],
        );
    }
    subtitle
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FlakeGateLayout {
    pub(crate) card: Area,
    pub(crate) list: Area,
    pub(crate) close: Area,
    /// The control that raises one card for everything still owed. It is
    /// absent when nothing is owed.
    pub(crate) sign_off_all: Area,
    /// Beside it, the control that raises one card for one pass of
    /// everything still owed. It is absent when nothing is owed.
    pub(crate) sign_off_one_pass: Area,
}

pub(crate) fn flake_gate_layout(sidebar: i32, width: u32, height: u32) -> FlakeGateLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().overlays;
    let sign_off_height = theme.metric(spacing.flake_gate_sign_off_height);
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let minimum_card = seeddesk_ui::appearance::metric(196) + FLAKE_GATE_PADDING * 2;
    let content_left = if width.saturating_sub(sidebar) < minimum_card + FLAKE_GATE_MARGIN * 2 {
        0
    } else {
        sidebar
    };
    let content_width = width.saturating_sub(content_left).max(1);
    let card_width = content_width
        .saturating_sub(FLAKE_GATE_MARGIN * 2)
        .clamp(1, FLAKE_GATE_CARD_MAX_WIDTH);
    let card_height = height
        .saturating_sub(FLAKE_GATE_MARGIN * 2)
        .clamp(1, FLAKE_GATE_CARD_MAX_HEIGHT);
    let card = Area {
        x: content_left + (content_width - card_width) / 2,
        y: ((height - card_height) / 2).max(0),
        width: card_width,
        height: card_height,
    };
    let list_top = theme.metric(spacing.flake_gate_list_top).min(card.height);
    let gap = seeddesk_ui::appearance::metric(12);
    let inner_width = card.width.saturating_sub(FLAKE_GATE_PADDING * 2).max(1);
    let wrap = inner_width < seeddesk_ui::appearance::metric(196) * 2 + gap;
    let footer = theme.metric(spacing.flake_gate_footer_height)
        + if wrap { sign_off_height + gap } else { 0 };
    let footer_control_width = if wrap {
        inner_width
    } else {
        seeddesk_ui::appearance::metric(196)
    };
    let sign_off_all = Area {
        x: card.x + card.width - FLAKE_GATE_PADDING - footer_control_width,
        y: card.y + card.height - FLAKE_GATE_PADDING - sign_off_height,
        width: footer_control_width,
        height: sign_off_height,
    };
    FlakeGateLayout {
        card,
        list: Area {
            x: card.x + FLAKE_GATE_PADDING,
            y: card.y + list_top,
            width: card.width.saturating_sub(FLAKE_GATE_PADDING * 2).max(1),
            height: card
                .height
                .saturating_sub(list_top + FLAKE_GATE_PADDING + footer)
                .max(0),
        },
        close: Area {
            x: card.x + card.width - FLAKE_GATE_PADDING - sign_off_height,
            y: card.y + FLAKE_GATE_PADDING,
            width: sign_off_height,
            height: sign_off_height,
        },
        sign_off_one_pass: Area {
            x: if wrap {
                sign_off_all.x
            } else {
                sign_off_all.x - gap - footer_control_width
            },
            y: if wrap {
                sign_off_all.y - gap - sign_off_all.height
            } else {
                sign_off_all.y
            },
            ..sign_off_all
        },
        sign_off_all,
    }
}

impl FlakeGateLayout {
    pub(crate) fn visible_rows(&self) -> usize {
        let theme = mutator_theme();
        let row_height = theme.metric(theme.spacing().overlays.flake_gate_row_height);
        usize::try_from(self.list.height / row_height)
            .unwrap_or(0)
            .max(1)
    }

    /// Where the `row`th drawn row sits, counted from the first one the card
    /// is showing. Headings are shorter than the tests beneath them, so a
    /// row's place depends on what stands above it.
    pub(crate) fn row_area(&self, rows: &[FlakeGateRow], scroll: usize, row: usize) -> Area {
        let theme = mutator_theme();
        let spacing = &theme.spacing().overlays;
        let section_height = theme.metric(spacing.flake_gate_section_height);
        let row_height = theme.metric(spacing.flake_gate_row_height);
        let mut y = self.list.y;
        for above in rows.iter().skip(scroll).take(row.saturating_sub(scroll)) {
            y += match above {
                FlakeGateRow::Section(_) => section_height,
                FlakeGateRow::Check(_) => row_height,
            };
        }
        let height = match rows.get(row) {
            Some(FlakeGateRow::Section(_)) => section_height,
            _ => row_height,
        };
        // The list's scrollbar stands in a margin of its own at its right
        // edge, so a row's status and its Sign off control never lie under
        // the bar a press there takes hold of.
        Area {
            x: self.list.x,
            y,
            width: (self.list.width - scrollbar_width() - crate::SCROLLBAR_GRIP * 2).max(1),
            height,
        }
    }

    /// Only complete rows are painted and therefore allowed to offer input.
    pub(crate) fn visible_row_area(
        &self,
        rows: &[FlakeGateRow],
        scroll: usize,
        row: usize,
    ) -> Option<Area> {
        if row < scroll || row >= rows.len() || self.list.width <= 0 || self.list.height <= 0 {
            return None;
        }
        let area = self.row_area(rows, scroll, row);
        (area.y >= self.list.y && area.y + area.height <= self.list.y + self.list.height)
            .then_some(area)
    }

    pub(crate) fn sign_off_area(&self, row: Area) -> Area {
        let theme = mutator_theme();
        let spacing = &theme.spacing().overlays;
        let width = theme.metric(spacing.flake_gate_sign_off_width);
        let height = theme.metric(spacing.flake_gate_sign_off_height);
        Area {
            x: row.x + row.width - width,
            y: row.y + row.height - height - 6,
            width,
            height,
        }
    }

    pub(crate) fn row_at(
        &self,
        position: (f64, f64),
        rows: &[FlakeGateRow],
        scroll: usize,
    ) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() || !self.list.contains(x, y) {
            return None;
        }
        (scroll..rows.len())
            .map_while(|row| {
                self.visible_row_area(rows, scroll, row)
                    .map(|area| (row, area))
            })
            .find_map(|(row, area)| area.contains(x, y).then_some(row))
    }

    pub(crate) fn scrollbar(&self, rows: usize, scroll: usize) -> Scrollbar {
        Scrollbar {
            x: self.list.x + self.list.width - scrollbar_width(),
            track_top: self.list.y,
            track_height: self.list.height.max(0),
            total: i64::try_from(rows).unwrap_or(i64::MAX),
            visible: i64::try_from(self.visible_rows()).unwrap_or(i64::MAX),
            offset: i64::try_from(scroll).unwrap_or(i64::MAX),
        }
    }
}

pub(crate) fn flake_gate_target(
    position: (f64, f64),
    sidebar: i32,
    width: u32,
    height: u32,
    gate: &FlakeGateWire,
    panel: &FlakeGatePanel,
) -> ClickTarget {
    let layout = flake_gate_layout(sidebar, width, height);
    let (x, y) = position;
    if !layout.card.contains(x, y) {
        return ClickTarget::CloseFlakeGate;
    }
    if layout.close.contains(x, y) {
        return ClickTarget::CloseFlakeGate;
    }
    let rows = flake_gate_rows(gate);
    if gate.remaining() > 0 && layout.sign_off_all.contains(x, y) {
        return ClickTarget::FlakeSignOffAll;
    }
    if gate.remaining() > 0 && layout.sign_off_one_pass.contains(x, y) {
        return ClickTarget::FlakeSignOffOnePass;
    }
    if let Some(row) = layout.row_at(position, &rows, panel.scroll) {
        if let Some(FlakeGateRow::Check(index)) = rows.get(row).copied() {
            let signable = gate
                .checks
                .get(index)
                .is_some_and(|check| check.standing.can_be_signed_off());
            let Some(area) = layout.visible_row_area(&rows, panel.scroll, row) else {
                return ClickTarget::FlakeGateCard;
            };
            if signable && layout.sign_off_area(area).contains(x, y) {
                return ClickTarget::FlakeSignOff(index);
            }
        }
    }
    // Everywhere else inside the card keeps the press and does nothing, so a
    // hand resting on the panel never closes it.
    ClickTarget::FlakeGateCard
}

/// Draw the panel over the conversation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_flake_gate(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    font: &Font,
    gate: &FlakeGateWire,
    panel: &FlakeGatePanel,
    hovered: Option<usize>,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().overlays;
    let name_size = theme.text(typography.flake_gate_name);
    let detail_size = theme.text(typography.flake_gate_detail);
    let name_color = theme.color(palette.overlays.flake_gate_name);
    let detail_color = theme.color(palette.overlays.flake_gate_detail);
    let section_color = theme.color(palette.overlays.flake_gate_section);
    let signed_off_color = theme.color(palette.status.attention);
    let sign_off_width = theme.metric(theme.spacing().overlays.flake_gate_sign_off_width);
    let layout = flake_gate_layout(sidebar, width, height);
    let shade_left = if layout.card.x < sidebar { 0 } else { sidebar };
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        shade_left,
        0,
        pixel_width.saturating_sub(shade_left),
        pixel_height,
        theme.veil(palette.card.veil),
    );
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::card());
    let text_left = card.x + FLAKE_GATE_PADDING;
    let text_room = card.width - FLAKE_GATE_PADDING * 2;
    draw_text(
        canvas,
        font,
        text_left,
        card.y + seeddesk_ui::appearance::metric(40),
        "Flake Gate",
        theme.text(typography.flake_gate_title),
        name_color,
    );
    draw_fitted_text(
        canvas,
        font,
        text_left,
        card.y + seeddesk_ui::appearance::metric(66),
        &flake_gate_subtitle(gate),
        text_room,
        detail_size,
        detail_color,
    );
    let rows = flake_gate_rows(gate);
    let sign_off_look = looks::overlays::flake_gate_sign_off();
    for row in panel.scroll..rows.len() {
        let Some(area) = layout.visible_row_area(&rows, panel.scroll, row) else {
            break;
        };
        match rows[row] {
            FlakeGateRow::Section(section) => {
                draw_text(
                    canvas,
                    font,
                    area.x,
                    area.y + area.height - 8,
                    &section.text(),
                    detail_size,
                    section_color,
                );
            }
            FlakeGateRow::Check(index) => {
                let Some(check) = gate.checks.get(index) else {
                    continue;
                };
                skins::on(canvas).menu_item(
                    area,
                    &looks::overlays::flake_gate_row(),
                    State::REST
                        .hovered(hovered == Some(row))
                        .selected(panel.highlighted == row),
                );
                let standing = check.row_text(gate.required_repetitions);
                let standing_color = flake_standing_color_with(&theme, &check.standing);
                let standing_width = text_width(font, &standing, detail_size).ceil() as i32;
                let name_room = (area.width - standing_width - 24).max(1);
                draw_fitted_text(
                    canvas,
                    font,
                    area.x + 8,
                    area.y + seeddesk_ui::appearance::metric(19),
                    &check.name,
                    name_room,
                    name_size,
                    name_color,
                );
                draw_text_right_aligned(
                    canvas,
                    font,
                    area.x + area.width - 8,
                    area.y + seeddesk_ui::appearance::metric(19),
                    &standing,
                    detail_size,
                    standing_color,
                );
                let mut detail = format!("{} · {}", check.kind_label(), check.container);
                if let Some(extra) = check.standing.detail_text() {
                    detail.push_str(" · ");
                    detail.push_str(extra);
                }
                let signable = check.standing.can_be_signed_off();
                let detail_room = if signable {
                    (area.width - sign_off_width - 24).max(1)
                } else {
                    (area.width - 16).max(1)
                };
                draw_fitted_text(
                    canvas,
                    font,
                    area.x + 8,
                    area.y + seeddesk_ui::appearance::metric(37),
                    &detail,
                    detail_room,
                    detail_size,
                    detail_color,
                );
                if signable {
                    let control = layout.sign_off_area(area);
                    draw_skinned_button(
                        canvas,
                        font,
                        control,
                        &sign_off_look,
                        State::REST,
                        control.y + control.height - 7,
                        panel_text("p0822"),
                        detail_size,
                        signed_off_color,
                    );
                }
            }
        }
    }
    if rows.len() > layout.visible_rows() {
        draw_scrollbar(canvas, layout.scrollbar(rows.len(), panel.scroll));
    }
    if gate.remaining() > 0 {
        for (control, label) in [
            (layout.sign_off_one_pass, panel_text("p0823").to_owned()),
            (
                layout.sign_off_all,
                panel_format("p0824", &[("value0", &format!("{}", gate.remaining()))]),
            ),
        ] {
            draw_skinned_button(
                canvas,
                font,
                control,
                &sign_off_look,
                State::REST,
                control.y + control.height - 7,
                &label,
                detail_size,
                signed_off_color,
            );
        }
    }
    draw_centered_text(
        canvas,
        font,
        layout.close.x + layout.close.width / 2,
        layout.close.y + layout.close.height - 6,
        "×",
        theme.text(typography.flake_gate_close),
        detail_color,
    );
}

fn flake_standing_color_with(theme: &MutatorTheme, standing: &FlakeCheckStanding) -> Color {
    let palette = theme.palette();
    theme.color(match standing {
        FlakeCheckStanding::Outstanding => palette.overlays.flake_gate_detail,
        FlakeCheckStanding::Repeated => palette.status.landed,
        FlakeCheckStanding::Failed { .. } => palette.transcript.failure_accent,
        FlakeCheckStanding::Unqualifiable { .. } => palette.status.attention,
    })
}

#[cfg(test)]
pub(crate) fn flake_standing_color(standing: &FlakeCheckStanding) -> Color {
    flake_standing_color_with(&mutator_theme(), standing)
}

/// How many tests one sign-off card names before it starts counting them
/// instead. The card is what the person reads before deciding, so it lists
/// every test it can and never silently shortens the decision.
const FLAKE_SIGN_OFF_LISTED: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FlakeSignOffLayout {
    pub(crate) card: Area,
    pub(crate) sign_off: Area,
    pub(crate) cancel: Area,
}

/// The card stands where every other trusted card in this window stands, and
/// answers with the same two controls in the same places.
pub(crate) fn flake_sign_off_layout(width: u32, height: u32) -> FlakeSignOffLayout {
    let diagnostic = diagnostic_consent_layout(width, height);
    FlakeSignOffLayout {
        card: diagnostic.card,
        sign_off: Area {
            x: diagnostic.review.x,
            y: diagnostic.review.y,
            width: diagnostic.share.x + diagnostic.share.width - diagnostic.review.x,
            height: diagnostic.review.height,
        },
        cancel: diagnostic.deny,
    }
}

/// Deliberately pointer-only approval; the card can appear while typing.
pub(crate) fn flake_sign_off_key_target(keysym: Keysym) -> Option<ClickTarget> {
    (keysym == Keysym::Escape).then_some(ClickTarget::CancelFlakeSignOff)
}

pub(crate) fn flake_sign_off_target(position: (f64, f64), width: u32, height: u32) -> ClickTarget {
    let layout = flake_sign_off_layout(width, height);
    let (x, y) = position;
    if layout.sign_off.contains(x, y) {
        ClickTarget::ConfirmFlakeSignOff
    } else if layout.cancel.contains(x, y) {
        ClickTarget::CancelFlakeSignOff
    } else {
        // Everywhere else keeps the press. A card this consequential is never
        // dismissed by a press that missed it.
        ClickTarget::FlakeSignOffCard
    }
}

pub(crate) fn flake_sign_off_question(targets: usize, scope: FlakeSignOffScope) -> String {
    match (scope, targets) {
        (FlakeSignOffScope::Tests, 1) => panel_text("p0825").to_owned(),
        (FlakeSignOffScope::Tests, targets) => {
            panel_format("p0826", &[("targets", &format!("{}", targets))])
        }
        (FlakeSignOffScope::OnePass, 1) => panel_text("p0827").to_owned(),
        (FlakeSignOffScope::OnePass, targets) => {
            panel_format("p0828", &[("targets", &format!("{}", targets))])
        }
    }
}

pub(crate) fn flake_sign_off_explanation(scope: FlakeSignOffScope) -> [&'static str; 3] {
    // Keep the compatibility shape; the actual paragraph is one catalog message.
    [
        panel_text(match scope {
            FlakeSignOffScope::Tests => "permissions.signoff.tests",
            FlakeSignOffScope::OnePass => "permissions.signoff.pass",
        }),
        "",
        "",
    ]
}

pub(crate) fn flake_sign_off_body(
    font: &Font,
    width: u32,
    height: u32,
    request: &FlakeSignOffRequest,
    scroll: i32,
) -> ApprovalBody {
    use seeddesk_ui::appearance::metric;
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = theme.typography();
    let name_size = theme.text(typography.overlays.flake_gate_name);
    let detail_size = theme.text(typography.overlays.flake_gate_detail);
    let name_color = theme.color(palette.overlays.flake_gate_name);
    let detail_color = theme.color(palette.overlays.flake_gate_detail);
    let layout = flake_sign_off_layout(width, height);
    let mut paragraphs = vec![
        (
            flake_sign_off_question(request.targets.len(), request.scope),
            theme.text(typography.card.trusted_title),
            metric(28),
            theme.color(palette.card.trusted_title),
        ),
        (
            panel_text("p0835").to_owned(),
            theme.text(typography.overlays.consent_subtitle),
            metric(18),
            theme.color(palette.card.trusted_notice),
        ),
    ];
    for target in request.targets.iter().take(FLAKE_SIGN_OFF_LISTED) {
        paragraphs.push((target.name.clone(), name_size, metric(21), name_color));
    }
    let beyond = request.targets.len().saturating_sub(FLAKE_SIGN_OFF_LISTED);
    if beyond > 0 {
        paragraphs.push((
            panel_format("p0836", &[("beyond", &format!("{}", beyond))]),
            name_size,
            metric(21),
            detail_color,
        ));
    }
    paragraphs.push((
        flake_sign_off_explanation(request.scope)[0].to_owned(),
        detail_size,
        metric(18),
        theme.color(palette.overlays.flake_sign_off_explanation),
    ));
    // The question is the card's title, set in the theme's heading face.
    ApprovalBody::headed(
        font,
        ApprovalBody::viewport(layout.card, layout.sign_off),
        1,
        paragraphs,
        scroll,
    )
}

pub(crate) fn render_flake_sign_off(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    request: &FlakeSignOffRequest,
    presented: bool,
    scroll: i32,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let detail_color = theme.color(palette.overlays.flake_gate_detail);
    let button_size = theme.text(theme.typography().overlays.flake_sign_off_button_label);
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        0,
        0,
        pixel_width,
        pixel_height,
        theme.veil(palette.card.modal_veil),
    );
    let layout = flake_sign_off_layout(width, height);
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::trusted_card());
    flake_sign_off_body(font, width, height, request, scroll).render(canvas, font);
    let button_look = looks::overlays::flake_sign_off_button();
    for (area, label, color) in [
        (
            layout.sign_off,
            panel_text("p0837"),
            if presented {
                // Sign-off controls use the amber of unfinished Flake Gate
                // business, never the green a repeated test earns.
                theme.color(palette.status.attention)
            } else {
                detail_color
            },
        ),
        (layout.cancel, panel_text("p0295"), detail_color),
    ] {
        draw_skinned_button(
            canvas,
            font,
            area,
            &button_look,
            State::REST,
            area.y + area.height / 2 + 5,
            label,
            button_size,
            color,
        );
    }
}

#[cfg(test)]
mod footer_tests {
    use super::*;
    #[test]
    fn narrow_footer_wraps_without_overlapping_or_leaving_its_card() {
        for sidebar in [168, 230, 500] {
            let layout = flake_gate_layout(sidebar, 640, 480);
            let one = layout.sign_off_one_pass;
            let all = layout.sign_off_all;
            assert!(one.y + one.height <= all.y || one.x + one.width <= all.x);
            for area in [one, all] {
                assert!(
                    area.x >= layout.card.x
                        && area.x + area.width <= layout.card.x + layout.card.width
                );
                assert!(
                    area.y >= layout.card.y
                        && area.y + area.height <= layout.card.y + layout.card.height
                );
            }
            assert!(layout.list.y + layout.list.height <= one.y);
        }
        let wide = flake_gate_layout(230, 1280, 720);
        assert_eq!(wide.sign_off_all.y, wide.sign_off_one_pass.y);
    }
}

#[cfg(test)]
mod sign_off_body_tests {
    use super::*;
    use crate::tests_prelude::*;
    #[test]
    fn sign_off_bodies_fit_or_scroll_at_every_size_scope_and_frozen_target_count() {
        let original = seeddesk_ui::appearance::current();
        let font = test_font();
        for size in seeddesk_ui::appearance::TextSize::CHECKED {
            let mut snapshot = original.clone();
            snapshot.preferences.text_size = size;
            seeddesk_ui::appearance::adopt(snapshot);
            for (width, height) in [(640, 480), (1280, 800)] {
                for scope in [FlakeSignOffScope::Tests, FlakeSignOffScope::OnePass] {
                    for count in [1usize, 10, 11, 500] {
                        let request = FlakeSignOffRequest::new(
                            "chat".to_owned(),
                            (0..count)
                                .map(|index| FlakeSignOffTarget {
                                    name: format!("test-{index:03}"),
                                    identity: format!("id-{index}"),
                                    fingerprint: format!("content-{index}"),
                                })
                                .collect(),
                            scope,
                        );
                        let first = flake_sign_off_body(&font, width, height, &request, 0);
                        let last = flake_sign_off_body(&font, width, height, &request, i32::MAX);
                        let layout = flake_sign_off_layout(width, height);
                        assert!(first.viewport.height > 0);
                        assert!(first.viewport.x >= layout.card.x);
                        assert!(
                            first.scrollbar.x + scrollbar_width()
                                <= layout.card.x + layout.card.width
                        );
                        assert!(first.viewport.y + first.viewport.height < layout.sign_off.y);
                        assert_eq!(first.viewport, last.viewport);
                        assert_eq!(
                            last.scrollbar.offset,
                            (last.scrollbar.total - last.scrollbar.visible).max(0)
                        );
                        let omitted = count.saturating_sub(10);
                        assert_eq!(
                            first
                                .lines
                                .iter()
                                .filter(|(text, _, _, _)| text.starts_with("and "))
                                .count(),
                            usize::from(omitted > 0)
                        );
                        if omitted > 0 {
                            assert!(first
                                .lines
                                .iter()
                                .any(|(text, _, _, _)| text == &format!("and {omitted} more")));
                        }
                        assert_eq!(
                            first.scrollbar.thumb().is_some(),
                            first.scrollbar.total > first.scrollbar.visible
                        );
                        if count == 1 && width == 1280 {
                            assert!(
                                first.scrollbar.thumb().is_none(),
                                "a fitting single target needs no thumb"
                            );
                        }
                        let (_, baseline, _, _) = last.lines.last().unwrap();
                        assert!(*baseline - last.scrollbar.offset as i32 <= last.viewport.height);
                    }
                }
            }
        }
        seeddesk_ui::appearance::adopt(original);
    }
    #[test]
    fn the_full_sign_off_explanation_scrolls_clear_of_its_fixed_answers() {
        let original = seeddesk_ui::appearance::current();
        let font = test_font();
        for size in seeddesk_ui::appearance::TextSize::CHECKED {
            let mut snapshot = original.clone();
            snapshot.preferences.text_size = size;
            seeddesk_ui::appearance::adopt(snapshot);
            for scope in [FlakeSignOffScope::Tests, FlakeSignOffScope::OnePass] {
                let request = FlakeSignOffRequest::new("chat".to_owned(), (0..12).map(|index| FlakeSignOffTarget { name: format!("tests/extremely-long-suite-name-{index}/a-long-test-function-that-needs-wrapping").repeat(2), identity: format!("id-{index}"), fingerprint: format!("fingerprint-{index}") }).collect(), scope);
                let first = flake_sign_off_body(&font, 640, 480, &request, 0);
                assert!(first.scrollbar.total > first.scrollbar.visible);
                assert!(first.scrollbar.thumb().is_some());
                assert!(first
                    .lines
                    .iter()
                    .any(|(text, _, _, _)| text.contains("and 2 more")));
                let last = flake_sign_off_body(&font, 640, 480, &request, i32::MAX);
                assert_eq!(first.viewport, last.viewport);
                let (_, baseline, _, _) = last.lines.last().unwrap();
                assert!(*baseline - last.scrollbar.offset as i32 <= last.viewport.height);
                assert!(
                    last.viewport.y + last.viewport.height
                        < flake_sign_off_layout(640, 480).sign_off.y
                );
                assert_eq!(flake_sign_off_key_target(Keysym::Return), None);
            }
        }
        seeddesk_ui::appearance::adopt(original);
    }
}
