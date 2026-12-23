//! One measured layout supplies paint, hit testing, keyboard reveal and inspection.
use super::super::{inspect::collect_inventory, theme};
use super::{locale::text as tr, Action, Key, Panel, Row, Target};
use seeddesk_app_drawing::{
    canvas::Canvas,
    geom::Rect,
    text::{self, Align, Text},
    widget::{
        Hierarchy, WidgetInspectionPayload, WidgetInteractionState, WidgetInventoryPayload,
        WidgetSource,
    },
    widget_source,
};
use seeddesk_app_widgets::{
    controls::{self, ButtonStyle, Look, WrappedLabel},
    scroll_view::Extent,
    scrollbar::{self, Scrollbar},
};

const LAYOUT: WidgetSource = widget_source!(Definition);
const DRAW: WidgetSource = widget_source!(Draw);
const ACTION: WidgetSource = widget_source!(Action);

pub(super) struct Words {
    area: Rect,
    pub text: String,
    strong: bool,
}
#[derive(Debug, PartialEq, Eq)]
struct PlacedButton {
    area: Rect,
    target: Target,
    label: &'static str,
}
pub(super) struct Layout {
    pub extent: Extent,
    pub bar: Scrollbar,
    viewport: Rect,
    pub words: Vec<Words>,
    fields: Vec<(Rect, Key)>,
    buttons: Vec<PlacedButton>,
    rows: Vec<(Rect, String)>,
}
impl Layout {
    /// The control under `(x, y)` and where it stands.
    fn control_at(&self, x: f64, y: f64) -> Option<(Target, Rect)> {
        let target = self.target(x, y)?;
        let area = self.area(Some(&target))?;
        Some((target, area))
    }
    /// Whether every control stands exactly where it does in `other`, so only
    /// words differ.
    pub fn same_controls(&self, other: &Self) -> bool {
        self.extent == other.extent && self.buttons == other.buttons && self.fields == other.fields
    }
    pub fn area(&self, target: Option<&Target>) -> Option<Rect> {
        match target? {
            Target::Name(key) => self.fields.iter().find(|(_, k)| k == key).map(|(a, _)| *a),
            target => self
                .buttons
                .iter()
                .find(|b| &b.target == target)
                .map(|b| b.area),
        }
    }
    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        if !self.viewport.holds(x, y) {
            return None;
        }
        self.buttons
            .iter()
            .find(|b| b.area.holds(x, y))
            .map(|b| b.target.clone())
            .or_else(|| {
                self.fields
                    .iter()
                    .find(|(a, _)| a.holds(x, y))
                    .map(|(_, k)| Target::Name(*k))
            })
    }
}

fn button_label_layout(text: &Text, style: &ButtonStyle) -> WrappedLabel {
    let gap = theme::role_gap().max(1);
    WrappedLabel {
        top: gap,
        line_height: text.line_height(style.label_size),
        lead: gap,
    }
}

impl Panel {
    pub(super) fn layout(&self) -> Layout {
        self.layout_of(&self.shown)
    }
    /// Whether the pointer rests on something showing `next` would move or
    /// give another meaning: a row with something to press, the scrollbar, or
    /// any control that would not stay exactly where it is.
    pub(super) fn holds_still(&self, next: &[Row]) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let now = self.layout();
        if self.scroll.held() || (now.bar.is_shown() && now.bar.track.holds(x, y)) {
            return true;
        }
        let on_a_row = now.viewport.holds(x, y)
            && self.shown.iter().zip(&now.rows).any(|(row, (area, _))| {
                row.key != Key::Toolbar
                    && !(row.buttons.is_empty() && row.name.is_none())
                    && area.holds(x, y)
            });
        on_a_row || now.control_at(x, y) != self.layout_of(next).control_at(x, y)
    }
    pub(super) fn layout_of(&self, shown: &[Row]) -> Layout {
        let gap = theme::role_gap().max(1);
        let pad = theme::role_padding().max(1);
        let window = Rect::new(0, 0, self.width, self.height);
        // Reserve the bar even when hidden; async length never moves targets sideways.
        let (viewport, track) = window.split_right(theme::role_scrollbar_width());
        let left = viewport.x.saturating_add(pad);
        let width = (viewport.width - pad * 2).max(1);
        let line = self.text.line_height(theme::text_size());
        let small = self.text.line_height(theme::small_size());
        let mut words = Vec::new();
        let mut fields = Vec::new();
        let mut buttons = Vec::new();
        let mut rows = Vec::new();
        let mut y = pad;
        let mut push_wrapped = |y: &mut i32, source: &str, strong: bool| {
            let (size, height) = if strong {
                (theme::text_size(), line)
            } else {
                (theme::small_size(), small)
            };
            for text in text::wrap(&self.text, source, width, size) {
                words.push(Words {
                    area: Rect::new(left, *y, width, height),
                    text,
                    strong,
                });
                *y = y.saturating_add(height);
            }
        };
        let plain = ButtonStyle::standard(Look::Plain);
        let label_layout = button_label_layout(&self.text, &plain);
        for row in shown {
            let top = y;
            push_wrapped(&mut y, &row.title, true);
            for detail in &row.detail {
                push_wrapped(&mut y, detail, false);
            }
            if row.name.is_some() {
                y = y.saturating_add(gap);
                push_wrapped(&mut y, tr("Filename"), false);
                fields.push((Rect::new(left, y, width, theme::field_height()), row.key));
                y = y.saturating_add(theme::field_height());
                if self.name(row.key).is_some_and(|name| {
                    !seeddesk_app_services::obex_protocol::valid_received_name(name)
                }) {
                    push_wrapped(
                        &mut y,
                        tr("Use one filename that does not start with a dot, without path separators or invisible control characters."),
                        false,
                    );
                }
            }
            if !row.buttons.is_empty() {
                y = y.saturating_add(gap);
            }
            let (mut x, mut row_height) = (left, 0);
            for b in &row.buttons {
                let label = tr(b.label);
                let wanted = self
                    .text
                    .measure(label, plain.label_size)
                    .saturating_add(gap * 4)
                    .min(width)
                    .max(1);
                let count = label_layout.lines(&self.text, label, wanted, &plain).len();
                let height = theme::button_height().max(
                    i32::try_from(count)
                        .unwrap_or(i32::MAX)
                        .saturating_mul(label_layout.line_height)
                        .saturating_add(gap * 2),
                );
                if x > left && x.saturating_add(wanted) > left.saturating_add(width) {
                    y = y.saturating_add(row_height + gap);
                    x = left;
                    row_height = 0;
                }
                buttons.push(PlacedButton {
                    area: Rect::new(x, y, wanted, height),
                    target: Target::Button(row.key, Box::new(b.action.clone())),
                    label: b.label,
                });
                x = x.saturating_add(wanted + gap);
                row_height = row_height.max(height);
            }
            y = y.saturating_add(row_height).saturating_add(pad * 2);
            rows.push((
                Rect::new(left, top, width, y.saturating_sub(top)),
                row.title.clone(),
            ));
        }
        let extent = Extent::pixels(y, viewport.height);
        let offset = i32::try_from(self.scroll.within(extent)).unwrap_or(i32::MAX);
        words
            .iter_mut()
            .for_each(|w| w.area = w.area.offset(0, -offset));
        fields
            .iter_mut()
            .for_each(|(a, _)| *a = a.offset(0, -offset));
        buttons
            .iter_mut()
            .for_each(|b| b.area = b.area.offset(0, -offset));
        rows.iter_mut().for_each(|(a, _)| *a = a.offset(0, -offset));
        let bar = Scrollbar::vertical(
            track,
            i64::from(y),
            i64::from(viewport.height),
            i64::from(offset),
        );
        Layout {
            extent,
            bar,
            viewport,
            words,
            fields,
            buttons,
            rows,
        }
    }
}

pub(super) fn paint(panel: &Panel, canvas: &mut Canvas) {
    let layout = panel.layout();
    canvas.clear(theme::role_background());
    canvas.clipped(layout.viewport, |canvas| {
        for w in &layout.words {
            panel.text.draw_in(
                canvas,
                w.area,
                Align::Left,
                &w.text,
                if w.strong {
                    theme::text_size()
                } else {
                    theme::small_size()
                },
                if w.strong {
                    theme::role_text_strong()
                } else {
                    theme::role_text_muted()
                },
            );
        }
        for (area, key) in &layout.fields {
            if let Some(field) = panel.fields.get(key) {
                controls::styled_field_box(
                    canvas,
                    &panel.text,
                    *area,
                    area.inset_xy(theme::role_gap(), 0),
                    field,
                    panel.focus == Some(Target::Name(*key)),
                    tr("Filename"),
                    &theme::field(),
                );
            }
        }
        for b in &layout.buttons {
            let destructive = matches!(&b.target,Target::Button(_,action) if matches!(action.as_ref(),Action::DiscardRecovered(_)|Action::Request(seeddesk_app_services::obex_protocol::Request::DiscardReceivedData{..})));
            let style = ButtonStyle::standard(if destructive {
                Look::Danger
            } else {
                Look::Plain
            })
            .focused(panel.focus.as_ref() == Some(&b.target));
            let state =
                panel
                    .pressing
                    .state(&b.target, panel.hovered.as_ref(), panel.enabled(&b.target));
            controls::wrapped_button(
                canvas,
                &panel.text,
                b.area,
                tr(b.label),
                &style,
                state,
                button_label_layout(&panel.text, &style),
            );
        }
    });
    layout.bar.paint(canvas, scrollbar::Look::standard());
}

pub(super) fn inspect(panel: &Panel, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let layout = panel.layout();
    let window = Rect::new(0, 0, panel.width, panel.height);
    if !window.holds(x, y) {
        return None;
    }
    let clip = |area: Rect| area.intersect(layout.viewport);
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        tr("Bluetooth file transfers"),
        "page",
        false,
        window,
        &[LAYOUT, DRAW],
    );
    if let Some((area, title)) = layout.rows.iter().find(|(a, _)| clip(*a).holds(x, y)) {
        nodes.push_rect(title, "section", false, clip(*area), &[LAYOUT, DRAW]);
    }
    if let Some(b) = layout.buttons.iter().find(|b| clip(b.area).holds(x, y)) {
        nodes.push_rect(
            tr(b.label),
            "button",
            true,
            clip(b.area),
            &[DRAW, LAYOUT, ACTION],
        );
    } else if let Some((area, _)) = layout.fields.iter().find(|(a, _)| clip(*a).holds(x, y)) {
        nodes.push_rect(
            tr("Filename"),
            "text-field",
            true,
            clip(*area),
            &[DRAW, LAYOUT, ACTION],
        );
    } else if layout.bar.track.holds(x, y) && layout.bar.is_shown() {
        nodes.push_rect(
            tr("Scroll file transfers"),
            "scrollbar",
            true,
            layout.bar.track,
            &[scrollbar::DRAW, LAYOUT],
        );
    } else if let Some(w) = layout.words.iter().find(|w| clip(w.area).holds(x, y)) {
        let role = if w.strong { "heading" } else { "label" };
        nodes.push_rect(&w.text, role, false, clip(w.area), &[DRAW, LAYOUT]);
    }
    nodes.finish(x, y)
}

pub(super) fn inventory(panel: &Panel, max: u32) -> WidgetInventoryPayload {
    let layout = panel.layout();
    let clip = |area: Rect| area.intersect(layout.viewport);
    let mut probes = vec![Rect::new(0, 0, panel.width, panel.height)];
    probes.extend(layout.rows.iter().map(|(a, _)| clip(*a)));
    probes.extend(layout.words.iter().map(|w| clip(w.area)));
    probes.extend(layout.fields.iter().map(|(a, _)| clip(*a)));
    probes.extend(layout.buttons.iter().map(|b| clip(b.area)));
    if layout.bar.is_shown() {
        probes.push(layout.bar.track);
    }
    collect_inventory(
        probes,
        max,
        |x, y| inspect(panel, x, y),
        |x, y| layout.target(x, y),
        |node, target| {
            let enabled =
                node.interactive && target.map_or(layout.bar.is_shown(), |t| panel.enabled(t));
            let interaction = WidgetInteractionState {
                interactive: node.interactive,
                enabled,
                supports_press: enabled,
                focused: node.interactive.then_some(target == panel.focus.as_ref()),
                ..Default::default()
            };
            let value = (node.role == "text-field")
                .then(|| match target {
                    Some(Target::Name(key)) => {
                        panel.fields.get(key).and_then(|f| f.inventory_value())
                    }
                    _ => None,
                })
                .flatten();
            (interaction, value)
        },
    )
}
