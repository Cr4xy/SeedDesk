//! Builds inspection answers from crate::pages::keyrings::layout with Hierarchy::finish containment
//! checks, referencing source-location constants beside the real code rather than this file
//! (enforced by test).
//! Security invariant: inspection answers never include secret values, reporting only character
//! count.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_widgets::split_pane;

use crate::pages::keyrings::app::{self, App, Row, Target};
use crate::pages::keyrings::dialog::Dialog;
use crate::pages::keyrings::layout::{self, Layout};
use crate::pages::keyrings::paint;
use crate::pages::keyrings::widget::{Hierarchy, WidgetInspectionPayload, WidgetSource};
use crate::service_locale as loc;

const FIELD_SOURCES: &[WidgetSource] = &[
    layout::WINDOW_DEFINITION,
    paint::DETAIL_DRAW,
    app::PRESS_HIT_TEST,
    app::TYPING_ACTION,
];

struct Probe<'a> {
    nodes: &'a mut Hierarchy,
    x: f64,
    y: f64,
}

impl<'a> Probe<'a> {
    fn hit(
        &mut self,
        area: Rect,
        label: impl Into<String>,
        role: &'static str,
        interactive: bool,
        sources: &[WidgetSource],
    ) -> bool {
        if !area.holds(self.x, self.y) {
            return false;
        }
        self.nodes
            .push_rect(label, role, interactive, area, sources);
        true
    }
}

/// Describe whatever this window drew at one surface-local point.
#[must_use]
pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    payload_in(app, &layout::compute(app), x, y)
}

fn payload_in(app: &App, layout: &Layout, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() || !layout.window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        loc::text(paint::PAGE),
        "page",
        false,
        layout.window,
        &[layout::WINDOW_DEFINITION, paint::WINDOW_DRAW],
    );

    if let (Some(open), Some(placed)) = (app.dialog.as_ref(), layout.dialog.as_ref()) {
        dialog(app, open, placed, &mut nodes, x, y);
        return nodes.finish(x, y);
    }
    let divider = split_pane::Described {
        first: "the keyrings",
        second: "the item's details",
        placed: layout::COLUMN_SPLIT,
    };
    if layout.split.inspect(&mut nodes, divider, x, y) {
        return nodes.finish(x, y);
    }
    if layout.header.holds(x, y) {
        nodes.push_rect(
            loc::text(paint::TITLE),
            "header",
            false,
            layout.header,
            &[paint::HEADER_DRAW],
        );
    } else if layout.sidebar.area.holds(x, y) {
        sidebar(app, layout, &mut nodes, x, y);
    } else if layout.detail.area.holds(x, y) {
        detail(app, layout, &mut nodes, x, y);
    } else if layout::retry_area(layout.status).holds(x, y) {
        nodes.push_rect(
            loc::text("Reopen failed save"),
            "button",
            true,
            layout::retry_area(layout.status),
            &[paint::BUTTON_DRAW, layout::HIT_TEST, app::SAVE_ACTION],
        );
    } else {
        paint::status(app, layout.status).inspect(
            &mut nodes,
            x,
            y,
            &[layout::WINDOW_DEFINITION, app::STATUS_DEFINITION],
        );
    }
    nodes.finish(x, y)
}

fn sidebar(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    let column = &layout.sidebar;
    nodes.push_rect(
        loc::text(app::KEYRINGS_HEADING),
        "group",
        false,
        column.area,
        &[paint::SIDEBAR_DRAW],
    );
    if let Some((action, area)) = column.buttons.iter().find(|(_, area)| area.holds(x, y)) {
        action_node(nodes, *action, *area);
        return;
    }
    if column.heading.holds(x, y) {
        nodes.push_rect(
            loc::text(app::KEYRINGS_HEADING),
            "heading",
            false,
            column.heading,
            &[paint::SIDEBAR_DRAW],
        );
        return;
    }
    if column.rows.is_empty() {
        if column.note.holds(x, y) {
            nodes.push_rect(
                if app.no_service {
                    loc::render(
                        &crate::pages::keyrings::secrets::Failure::NoService.owned_message(),
                    )
                } else {
                    loc::text(app::EMPTY_KEYRING_LINE).to_owned()
                },
                "note",
                false,
                column.note,
                &[paint::SIDEBAR_DRAW],
            );
        }
        return;
    }
    if !column.rows_area.holds(x, y) {
        return;
    }
    let Some(row) = column.rows.iter().find(|row| row.area.holds(x, y)) else {
        return;
    };
    let label = match row.row {
        Row::Keyring(at) => {
            let Some(keyring) = app.contents.keyring(at) else {
                return;
            };
            format!(
                "{} — {}",
                keyring.shown_label(),
                keyring.state_line(app.contents.is_default(&keyring.path))
            )
        }
        Row::Item(at) => {
            let Some(item) = app.contents.item(app.keyring_index().unwrap_or(0), at) else {
                return;
            };
            item.shown_label().to_owned()
        }
    };
    let enabled = app.enabled(Target::Row(row.row));
    let label = if enabled {
        label
    } else {
        loc::deferred_with_raw_fallback("{label} · Unavailable", "label", &label, "Unavailable:")
            .into()
    };
    nodes.push_rect(
        label,
        match row.row {
            Row::Keyring(_) => "tree-item",
            Row::Item(_) => "list-item",
        },
        enabled,
        row.area,
        &[paint::SIDEBAR_DRAW, layout::HIT_TEST, app::SELECT_ACTION],
    );
}

fn detail(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    let card = &layout.detail;
    if let Some((action, area)) = card.buttons.iter().find(|(_, area)| area.holds(x, y)) {
        action_node(nodes, *action, *area);
        return;
    }
    nodes.push_rect(
        loc::text(DETAIL_LABEL),
        "group",
        false,
        card.card,
        &[paint::DETAIL_DRAW],
    );
    if let Some(note) = app.detail_note() {
        if card.note.holds(x, y) {
            nodes.push_rect(note, "note", false, card.note, &[paint::DETAIL_DRAW]);
        }
        return;
    }
    let mut p = Probe { nodes, x, y };
    if p.hit(
        card.name.area,
        loc::deferred_with_raw_fallback("Name: {name}", "name", app.form.label.text(), "Name:")
            .to_string(),
        "text-field",
        true,
        FIELD_SOURCES,
    ) || p.hit(
        card.attributes_heading,
        loc::text(app::ATTRIBUTES_HEADING),
        "heading",
        false,
        &[paint::DETAIL_DRAW],
    ) || (card.attributes_bar.is_shown()
        && p.hit(
            card.attributes_bar.track,
            loc::text("Scroll the attributes"),
            "scrollbar",
            true,
            &[
                layout::WINDOW_DEFINITION,
                seeddesk_app_widgets::scrollbar::DRAW,
                app::ATTRIBUTE_SCROLL_ACTION,
            ],
        ))
    {
        return;
    }
    if card.attributes_area.holds(x, y) {
        for row in &card.attributes {
            if row.remove.holds(x, y) {
                let key = app
                    .field(Target::AttributeKey(row.at))
                    .map_or("", |field| field.text());
                p.nodes.push_rect(
                    loc::deferred_with_raw_fallback(
                        "Take off the attribute {key}",
                        "key",
                        key,
                        "Remove attribute:",
                    )
                    .to_string(),
                    "button",
                    true,
                    row.remove.intersect(card.attributes_area),
                    &[paint::DETAIL_DRAW, layout::HIT_TEST, app::ATTRIBUTE_ACTION],
                );
                return;
            }
            for (area, target, key, heading) in [
                (
                    row.key.area,
                    Target::AttributeKey(row.at),
                    "Attribute name: {text}",
                    "Attribute name:",
                ),
                (
                    row.value.area,
                    Target::AttributeValue(row.at),
                    "Attribute value: {text}",
                    "Attribute value:",
                ),
            ] {
                if area.holds(x, y) {
                    let text = app.field(target).map_or("", |field| field.text());
                    p.nodes.push_rect(
                        loc::deferred_with_raw_fallback(key, "text", text, heading).to_string(),
                        "text-field",
                        true,
                        area.intersect(card.attributes_area),
                        FIELD_SOURCES,
                    );
                    return;
                }
            }
        }
    }
    if p.hit(
        card.add_attribute,
        loc::text(ADD_ATTRIBUTE_DESCRIPTION),
        "button",
        true,
        &[paint::BUTTON_DRAW, layout::HIT_TEST, app::ATTRIBUTE_ACTION],
    ) {
        return;
    }
    for (label, area, unix) in [
        (
            app::CREATED_LABEL,
            card.created.value,
            app.item().map_or(0, |item| item.created),
        ),
        (
            app::MODIFIED_LABEL,
            card.modified.value,
            app.item().map_or(0, |item| item.modified),
        ),
    ] {
        if area.holds(x, y) {
            let label = loc::format(
                "{label}: {value}",
                &[("label", loc::text(label)), ("value", &app.moment(unix))],
            );
            p.nodes
                .push_rect(label, "value", false, area, &[paint::DETAIL_DRAW]);
            return;
        }
    }
    // Report only the secret's character count, never the secret value itself.
    if card.secret.area.holds(x, y) {
        let label = loc::format(
            "{value}: {value2}",
            &[
                ("value", loc::text(app::SECRET_LABEL)),
                ("value2", &app.described_secret()),
            ],
        );
        p.nodes.push_rect(
            label,
            "password-field",
            true,
            card.secret.area,
            &[
                layout::WINDOW_DEFINITION,
                paint::SECRET_DRAW,
                app::PRESS_HIT_TEST,
                app::REVEAL_ACTION,
            ],
        );
        return;
    }
    if p.hit(
        card.reveal,
        loc::text(if app.form.revealed {
            HIDE_DESCRIPTION
        } else {
            REVEAL_DESCRIPTION
        }),
        "button",
        true,
        &[paint::SECRET_DRAW, layout::HIT_TEST, app::REVEAL_ACTION],
    ) || p.hit(
        card.save,
        loc::text(if app.save_label() == loc::text("Retry") {
            "Retry saving this unsaved item"
        } else {
            SAVE_DESCRIPTION
        }),
        "button",
        true,
        &[paint::BUTTON_DRAW, layout::HIT_TEST, app::SAVE_ACTION],
    ) {
        return;
    }
    for (label, area) in [
        (app::NAME_LABEL, card.name_label),
        (app::CREATED_LABEL, card.created.label),
        (app::MODIFIED_LABEL, card.modified.label),
        (app::SECRET_LABEL, card.secret_label),
    ] {
        if p.hit(
            area,
            loc::text(label),
            "label",
            false,
            &[paint::DETAIL_DRAW],
        ) {
            return;
        }
    }
}

fn dialog(
    app: &App,
    open: &Dialog,
    placed: &layout::DialogLayout,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) {
    // Return early outside the modal card so inspection does not fall through to the dimmed
    // underlying window.
    if !placed.card.holds(x, y) {
        return;
    }
    let title = open.title();
    let answers = layout::dialog_answers(open);
    seeddesk_app_widgets::dialog::inspect(
        nodes,
        &placed.frame,
        &layout::dialog_spec(app, open, &title, &answers),
        x,
        y,
        &[paint::DIALOG_DRAW],
        &[paint::BUTTON_DRAW, layout::HIT_TEST, app::DIALOG_ACTION],
    );
}

fn action_node(nodes: &mut Hierarchy, action: app::Action, area: Rect) {
    nodes.push_rect(
        action.description(),
        "button",
        true,
        area,
        &[
            app::ACTION_DEFINITION,
            paint::BUTTON_DRAW,
            layout::HIT_TEST,
            app::ACTION_ACTION,
        ],
    );
}

pub const DETAIL_LABEL: &str = "What is in this item";
pub const ADD_ATTRIBUTE_DESCRIPTION: &str = "Add an attribute to this item";
pub const REVEAL_DESCRIPTION: &str = "Show this item's secret";
pub const HIDE_DESCRIPTION: &str = "Hide this item's secret again";
pub const SAVE_DESCRIPTION: &str = "Save this item back to the keyring";

pub fn inventory(app: &App, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::{inventory_is_rect as is_rect, inventory_probe as probe};
    let layout = layout::compute(app);
    let mut points = Vec::new();
    let window = layout.window;
    probe!(&mut points, window, window, layout.header);
    probe!(&mut points, window, layout::retry_area(layout.status));
    for area in paint::status(app, layout.status).areas() {
        probe!(&mut points, window, area);
    }
    if let Some(dialog) = &layout.dialog {
        for area in dialog.frame.areas() {
            probe!(&mut points, window, area);
        }
    } else {
        let side = &layout.sidebar;
        probe!(
            &mut points,
            window,
            layout.split.grip,
            side.area,
            side.heading,
            side.note,
            side.bar.track,
            side.bar.thumb
        );
        for (_, area) in &side.buttons {
            probe!(&mut points, window, *area);
        }
        for row in &side.rows {
            probe!(&mut points, window, row.area);
        }
        let card = &layout.detail;
        probe!(
            &mut points,
            window,
            card.area,
            card.card,
            card.name_label,
            card.name.area,
            card.attributes_heading,
            card.attributes_bar.track,
            card.attributes_bar.thumb,
            card.add_attribute,
            card.created.label,
            card.created.value,
            card.modified.label,
            card.modified.value,
            card.secret_label,
            card.secret.area,
            card.reveal,
            card.save,
            card.note
        );
        for (_, area) in &card.buttons {
            probe!(&mut points, window, *area);
        }
        for row in &card.attributes {
            probe!(
                &mut points,
                window,
                row.key.area.intersect(card.attributes_area),
                row.value.area.intersect(card.attributes_area),
                row.remove.intersect(card.attributes_area)
            );
        }
    }
    seeddesk_app_ui::inventory::collect(
        crate::pages::keyrings::widget::build_id(),
        max_nodes,
        points,
        |x, y| payload_in(app, &layout, x, y),
        &[],
        |node| {
            if node.role == split_pane::ROLE {
                return split_pane::interaction(app.column_split.has_keys());
            }
            let mut state = node.interaction();
            if state.interactive {
                let rect = &node.region.spans[0].rectangle;
                let x = (f64::from(rect.x) + f64::from(rect.width) / 2.0) / 1024.0;
                let y = (f64::from(rect.y) + f64::from(rect.height) / 2.0) / 1024.0;
                if let Some(target) = layout.target(x, y) {
                    state.enabled(app.enabled(target));
                    state.focused = Some(app.focused_target() == Some(target));
                }
            }
            for row in &layout.sidebar.rows {
                if is_rect!(node, row.area)
                    && matches!(node.role.as_str(), "tree-item" | "list-item")
                {
                    state.selected = Some(app.selected_row() == Some(row.row));
                    if let Row::Keyring(at) = row.row {
                        state.expanded = Some(app.keyring_index() == Some(at));
                    }
                }
            }
            if is_rect!(node, layout.detail.reveal) && state.interactive {
                state.checked = Some(app.form.revealed);
            }
            state
        },
    )
}

#[cfg(test)]
mod tests {
    use super::payload;
    use crate::pages::keyrings::app::{
        Action, App, Row, LOCKED_KEYRING_LINE, RESTING_LINE, STATUS_DEFINITION,
    };
    use crate::pages::keyrings::dialog::Kind;
    use crate::pages::keyrings::fixture::{app, filled};
    use crate::pages::keyrings::keyring::Update;
    use crate::pages::keyrings::{layout, paint};
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::widget::{
        label_of, WidgetInspectionPayload as Payload, WidgetSource,
    };
    use seeddesk_app_widgets::split_pane;
    use seeddesk_settings_ui::test_support::rect_centre as rc;

    fn item_app() -> App {
        let mut a = filled();
        a.select_row(Row::Item(0));
        a
    }
    fn del_dlg() -> Kind {
        Kind::DeleteKeyring {
            collection: "/c/login".into(),
            label: "Login".into(),
        }
    }
    fn chk_src(a: &Payload) {
        assert_app_sources(a, pf!("src/pages/keyrings/"), true);
        let mut srcs = a.nodes.iter().flat_map(|n| &n.sources);
        assert!(srcs.all(|s| !s.path().ends_with("/inspect.rs")));
    }
    fn run(app: &App, p: &[Probe<'_>]) -> Vec<Payload> {
        let out = check_probes(1, p, |x, y| payload(app, x, y));
        out.iter().for_each(chk_src);
        out
    }
    fn one(app: &App, r: Rect, sp: &str, w: &str, inter: bool) -> Payload {
        run(app, &[(rc(r), sp, w, inter)]).pop().unwrap()
    }

    #[test]
    fn controls_actions_sidebar_divider_status_empty_card_and_dialog_masking() {
        let mut app = item_app();
        let l = layout::compute(&app);
        let item = l
            .sidebar
            .rows
            .iter()
            .find(|r| r.row == Row::Item(0))
            .unwrap();
        let msg = paint::status(&app, l.status).message;
        let rest = label_of(RESTING_LINE);
        let div_r = format!("page/{}", split_pane::ROLE);
        const DIV: &str = "Divider between the keyrings and the item's details";
        let ps = [
            (rc(l.detail.name.area), "", "Name: Mail", true),
            (
                rc(l.sidebar.rows[0].area),
                "",
                "Login — Opened by default",
                true,
            ),
            (rc(item.area), "", "Mail", true),
            (rc(l.split.grip), &div_r, DIV, true),
            (rc(msg), "page/status-bar/text", &rest, false),
            (rc(l.detail.save), "", "", true),
        ];
        let a = run(&app, &ps);
        let nf = a[0].nodes.last().unwrap();
        let files: Vec<_> = nf.sources.iter().map(WidgetSource::path).collect();
        let want = ["layout.rs", "paint.rs", "app.rs", "app.rs"]
            .map(|f| format!("{}{f}", pf!("src/pages/keyrings/")));
        assert!(nf.role == "text-field" && files == want);
        assert!(a[1].nodes.last().unwrap().role == "tree-item");
        assert!(a[2].nodes.last().unwrap().role == "list-item");
        assert_eq!(
            a[3].nodes[1].sources[0].path(),
            pf!("src/pages/keyrings/layout.rs")
        );
        assert!(a[4].nodes[1].label == "Status bar");
        assert!(a[4].nodes[2].sources.contains(&STATUS_DEFINITION));
        assert_eq!(a[5].nodes.last().unwrap().role, "button");

        for act in Action::ALL {
            let b = one(&app, l.button(act).unwrap(), "!", act.description(), true);
            assert_eq!(b.nodes.last().unwrap().role, "button");
        }
        let i = super::inventory(&app, 128);
        assert_inventory(&i, |x, y| payload(&app, x, y));
        for r in ["tree-item", "button", "text-field"] {
            let _ = find(&i, r, "");
        }
        let div = find(&i, split_pane::ROLE, "").interaction;
        assert!(div.interactive && !div.supports_press && div.focused == Some(false));

        let refusal = "The keyring would not save Mail.";
        app.apply(Update::Failed(refusal.into()));
        let msg = paint::status(&app, l.status).message;
        one(&app, msg, "page/status-bar/text", refusal, false);
        let _ = find(&super::inventory(&app, 128), "text", refusal);

        app.open_dialog(del_dlg());
        let card = layout::compute(&app).dialog.as_ref().unwrap().card;
        let mps = [
            (rc(l.detail.save), "page", "", false),
            (rc(l.split.grip), "", "", false),
            (rc(msg), "page", "", false),
            (rc(card), "", "", false),
        ];
        let masked = run(&app, &mps);
        assert!(masked[1].nodes.iter().all(|n| n.role != split_pane::ROLE));
        assert!(masked[3].nodes.iter().any(|n| n.role == "dialog"));

        let mut locked = filled();
        locked.select_row(Row::Keyring(1));
        let note = one(
            &locked,
            layout::compute(&locked).detail.note,
            "",
            LOCKED_KEYRING_LINE,
            false,
        );
        assert_eq!(note.nodes.last().unwrap().role, "note");
    }

    #[test]
    fn revealed_secret_is_redacted_across_inventory_and_full_grid() {
        let mut app = item_app();
        app.reveal();
        app.commands.clear();
        let upd = Update::Secret {
            id: 1,
            item: "/c/login/1".into(),
            result: Ok("correct horse".into()),
        };
        app.apply(upd);
        assert!(app.form.revealed);
        let i = super::inventory(&app, 128);
        assert!(!serde_json::to_string(&i).unwrap().contains("correct horse"));
        assert_inventory(&i, |x, y| payload(&app, x, y));
        let l = layout::compute(&app);
        one(
            &app,
            l.detail.secret.area,
            "",
            "Secret: 13 characters, hidden",
            true,
        );
        let sz = (l.window.width, l.window.height);
        assert_grid(sz, (5, 5), 0, false, |x, y| {
            let a = payload(&app, x, y)?;
            assert!(a.nodes.iter().all(|n| !n.label.contains("correct horse")));
            Some(a)
        });
    }

    #[test]
    fn out_of_bounds_and_grid_sweep_sources_and_containment() {
        let f = filled();
        assert_oob(f.width, f.height, |x, y| payload(&f, x, y));
        let it = item_app();
        let iw = layout::compute(&it).window;
        assert_grid((iw.width, iw.height), (9, 9), 0, false, |x, y| {
            let a = payload(&it, x, y)?;
            assert_eq!(a.nodes[0].role, "page");
            Some(a)
        });
        let mut dlg = item_app();
        dlg.open_dialog(del_dlg());
        for a in [app(), filled(), it, dlg] {
            let w = layout::compute(&a).window;
            assert_grid((w.width, w.height), (7, 7), 0, false, |x, y| {
                let ans = payload(&a, x, y)?;
                assert_eq!(ans.nodes[0].role, "page");
                chk_src(&ans);
                Some(ans)
            });
        }
    }
}
