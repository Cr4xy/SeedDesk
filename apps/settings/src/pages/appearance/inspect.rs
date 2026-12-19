use crate::localization::text as t;
use crate::pages::appearance::{
    app::{Action, App, Kind, Scope},
    layout, paint,
    picker::Target,
    widget::{Hierarchy, WidgetInspectionPayload},
};
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::number_field::{self, Part};
use seeddesk_ui::appearance::Placement;
use sha2::{Digest, Sha256};

/// The name anything reading this window knows one control by, which stays the
/// same however that control's words change.
fn control_id(action: Action) -> Option<String> {
    let static_id = match action {
        Action::ThemePermissions => "appearance-theme-permissions",
        Action::ToggleThemeList => "appearance-toggle-theme-list",
        Action::Theme(reference) => {
            return Some(match reference.as_str() {
                "original" => "appearance-theme-1".to_owned(),
                "paper" => "appearance-theme-2".to_owned(),
                "sci-fi" => "appearance-theme-3".to_owned(),
                "conversation-pit" => "appearance-theme-4".to_owned(),
                reference => {
                    let digest: String = Sha256::digest(reference.as_bytes())
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect();
                    format!("appearance-theme-repository-{digest}")
                }
            });
        }
        Action::Screen(index) => *[
            "appearance-screen-1",
            "appearance-screen-2",
            "appearance-screen-3",
            "appearance-screen-4",
        ]
        .get(index)?,
        Action::AllScreens => "appearance-all-screens",
        Action::Scope(Scope::Desktop) => "appearance-scope-desktop",
        Action::Scope(Scope::Lock) => "appearance-scope-lock",
        Action::LockFollow => "appearance-lock-follow",
        Action::Kind(Kind::Original) => "appearance-background-original",
        Action::Kind(Kind::Picture) => "appearance-background-picture",
        Action::Kind(Kind::Solid) => "appearance-background-solid",
        Action::Choose => "appearance-choose-picture",
        Action::Import => "appearance-import",
        Action::Path => "appearance-image-path",
        Action::Placement(Placement::Fill) => "appearance-placement-fill",
        Action::Placement(Placement::Fit) => "appearance-placement-fit",
        Action::Placement(Placement::Center) => "appearance-placement-center",
        Action::Placement(Placement::Tile) => "appearance-placement-tile",
        Action::CropLeft => "appearance-crop-left",
        Action::CropRight => "appearance-crop-right",
        Action::CropUp => "appearance-crop-up",
        Action::CropDown => "appearance-crop-down",
        Action::ColorSquare(Target::Primary) => "appearance-primary-color",
        Action::ColorStrip(Target::Primary) => "appearance-primary-hue",
        Action::ColorHex(Target::Primary) => "appearance-primary-hex",
        Action::ResetColor => "appearance-primary-reset",
        Action::ColorSquare(Target::Background) => "appearance-solid-color",
        Action::ColorStrip(Target::Background) => "appearance-solid-hue",
        Action::ColorHex(Target::Background) => "appearance-solid-hex",
        Action::TextSize => "appearance-text-size",
        Action::ResetTextSize => "appearance-text-size-reset",
        Action::Font => "appearance-interface-font",
        Action::Mono => "appearance-monospace-font",
        Action::Apply => "appearance-apply",
        Action::Retry => "appearance-retry",
        Action::PreviewField => "appearance-preview-field",
        _ => return None,
    };
    Some(static_id.to_owned())
}

fn role(action: Action) -> &'static str {
    if matches!(action, Action::Page(_)) {
        "tab"
    } else if action.group().is_some() {
        choice::ROLE
    } else if action.is_check_box() {
        "checkbox"
    } else if action == Action::TextSize {
        number_field::ROLE
    } else if action.is_field() {
        "text-field"
    } else {
        "button"
    }
}

pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let layout = layout::compute(app);
    if !layout.window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        t("Appearance page"),
        "page",
        false,
        layout.window,
        &[layout::DEFINITION, paint::WINDOW_DRAW],
    );
    if layout.tabs.holds(x, y) {
        let words = seeddesk_app_widgets::tabs::Described {
            list: t("Pages"),
            new_tab: "",
            empty: None,
            placed: layout::DEFINITION,
            select: crate::pages::appearance::app::ACTION,
            close: None,
            open: None,
        };
        layout
            .tabs
            .inspect(&mut nodes, &app.tab_strip(), &words, x, y);
    } else if layout.status.inspect(
        &mut nodes,
        x,
        y,
        &[layout::DEFINITION, layout::STATUS_DEFINITION],
    ) {
        // The button reading a notice in full stands in the room the line
        // keeps at its far end, so it is reported inside the line.
        if let Some(control) = layout
            .controls
            .iter()
            .find(|control| control.action == Action::Notice && control.area.holds(x, y))
        {
            nodes.push_rect(
                &control.label,
                role(control.action),
                app.action_enabled(control.action),
                control.area,
                &[
                    layout::DEFINITION,
                    paint::WINDOW_DRAW,
                    crate::pages::appearance::app::ACTION,
                ],
            );
        }
    } else if let Some(control) = layout
        .controls
        .iter()
        .rev()
        .find(|control| control.area.holds(x, y))
    {
        // A screen is one choice out of the set rather than something to
        // press, so it is reported inside the map it stands in, as a page is
        // inside the strip of tabs above.
        let (group, draw) = match control.action {
            Action::Screen(_) => (
                Some((t("Screens"), layout.screens.area)),
                paint::SCREENS_DRAW,
            ),
            Action::ColorSquare(_) | Action::ColorStrip(_) => {
                (Some((t("Color picker"), layout.body)), paint::PICKER_DRAW)
            }
            _ => (None, paint::WINDOW_DRAW),
        };
        if let Some((label, area)) = group {
            nodes.push_rect(label, "group", false, area, &[layout::DEFINITION, draw]);
        }
        nodes.push_rect(
            &control.label,
            role(control.action),
            app.action_enabled(control.action),
            control.area,
            &[
                layout::DEFINITION,
                draw,
                crate::pages::appearance::app::ACTION,
            ],
        );
        if control.action == Action::TextSize {
            let number = app.text_size_layout(control.area);
            for (part, area, label) in [
                (Part::Up, number.up, number_field::UP_LABEL),
                (Part::Down, number.down, number_field::DOWN_LABEL),
            ] {
                if area.holds(x, y) {
                    nodes.push_rect(
                        label,
                        number_field::ARROW_ROLE,
                        !app.busy && app.text_size.can_step(part),
                        area,
                        &[
                            layout::DEFINITION,
                            number_field::DRAW,
                            crate::pages::appearance::app::ACTION,
                        ],
                    );
                }
            }
        }
    } else if !layout.screens.area.is_empty() && layout.screens.area.holds(x, y) {
        nodes.push_rect(
            t("Screens"),
            "group",
            false,
            layout.screens.area,
            &[layout::DEFINITION, paint::SCREENS_DRAW],
        );
    } else if layout.preview.intersect(layout.body).holds(x, y) {
        // The preview box may run on under the body when a page is taller
        // than the window. Only its drawn part is a node, so only that part
        // answers: a point below the body belongs to the status line there.
        nodes.push_rect(
            t("Local appearance preview"),
            "preview",
            false,
            layout.preview.intersect(layout.body),
            &[paint::WINDOW_DRAW],
        );
    } else if app.notice_details && layout.body.holds(x, y) {
        nodes.push_rect(
            paint::notice_in_full(app),
            "status",
            false,
            layout.body,
            &[paint::WINDOW_DRAW],
        );
    }
    nodes.finish(x, y)
}

pub fn inventory(app: &App, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    let layout = layout::compute(app);
    // The text size field's arrows, which its own centre does not reach.
    let arrows = layout
        .controls
        .iter()
        .find(|control| control.action == Action::TextSize)
        .map(|control| app.text_size_layout(control.area));
    let points = std::iter::once(layout.window)
        .chain(layout.controls.iter().map(|control| control.area))
        .chain(arrows.iter().flat_map(|number| [number.up, number.down]))
        .chain([layout.preview.intersect(layout.body)])
        .chain(layout.status.areas())
        .chain(app.notice_details.then_some(layout.body))
        .filter(|area| !area.is_empty())
        .map(|area| {
            (
                f64::from(area.x + area.width / 2),
                f64::from(area.centre_y()),
            )
        })
        .collect::<Vec<_>>();
    let mut inventory = seeddesk_app_ui::inventory::collect(
        crate::pages::appearance::widget::build_id(),
        max_nodes,
        points,
        |x, y| payload(app, x, y),
        // A text field is no leaf here: the text size field's arrows are
        // buttons of their own inside it.
        &["button", "checkbox", "tab"],
        |node| {
            let control = layout
                .controls
                .iter()
                .find(|control| seeddesk_app_ui::inventory_is_rect!(node, control.area));
            let enabled = control.map_or(!app.editing_blocked(), |control| {
                app.action_enabled(control.action)
            });
            let usable = enabled && !seeddesk_ui::appearance::settling();
            if node.role == choice::ROLE {
                if let Some(control) = control {
                    return facts(choice::interaction(
                        app.selected(control.action) == Some(true),
                        usable,
                        Some(app.focus == Some(control.action)),
                    ));
                }
            }
            if node.role == number_field::ARROW_ROLE {
                for (part, area) in arrows
                    .iter()
                    .flat_map(|number| [(Part::Up, number.up), (Part::Down, number.down)])
                {
                    if seeddesk_app_ui::inventory_is_rect!(node, area) {
                        return facts(number_field::arrow_interaction(
                            &app.text_size,
                            part,
                            usable,
                        ));
                    }
                }
            }
            let mut interaction = node.interaction();
            interaction.enabled(usable);
            if node.role == "tab" {
                interaction.selected = layout.tabs.selected(node);
            }
            if let Some(control) = control {
                if node.role == "button" || node.role == "checkbox" {
                    if control.action.is_check_box() {
                        interaction.checked = app.selected(control.action);
                    } else {
                        interaction.selected = app.selected(control.action);
                    }
                } else if node.role == "text-field" && control.field {
                    interaction.focused = Some(app.focus == Some(control.action));
                }
            }
            interaction
        },
    );
    for node in &mut inventory.nodes {
        if node.role == "page" && node.label == t("Appearance page") {
            node.control_id = Some("appearance-window".into());
            node.value = Some(seeddesk_app_ui::inventory::Value::scope(
                None,
                app.apply_work(),
            ));
        } else if node.role == "preview" {
            // This is the exact public draft the preview paints. The saved
            // revision pins its Apply base; observation grants no mutation.
            node.control_id = Some("appearance-preview".into());
            node.value = Some(public_draft(app));
        }
        let Some(control) = layout
            .controls
            .iter()
            .find(|control| seeddesk_app_ui::inventory_is_rect!(node, control.area))
        else {
            continue;
        };
        node.control_id = control_id(control.action);
        if control.action == Action::Apply {
            // The visible action carries its prospective payload even when the
            // scrollable preview is below the viewport. This is not adoption.
            node.value = Some(public_draft(app));
        }
        if node.role != "text-field" {
            continue;
        }
        // The actual editor owns identity and value. Its current label is
        // presentation, and may change after every character or page switch.
        node.value = match control.action {
            Action::Path => app.path.inventory_value(),
            Action::TextSize => app.text_size.inventory_value(),
            Action::ColorHex(target) => app.hex_field(target).inventory_value(),
            Action::PreviewField => app.preview_field.inventory_value(),
            _ => continue,
        };
    }
    inventory.bound();
    inventory
}

fn facts(
    state: crate::pages::appearance::widget::WidgetInteractionState,
) -> seeddesk_app_ui::inventory::Interaction {
    seeddesk_app_ui::inventory::Interaction {
        interactive: state.interactive,
        enabled: state.enabled,
        supports_press: state.supports_press,
        focused: state.focused,
        checked: state.checked,
        selected: state.selected,
        expanded: state.expanded,
    }
}

fn public_draft(app: &App) -> seeddesk_app_ui::inventory::Value {
    if app.draft.validate().is_ok()
        && app
            .draft
            .outputs
            .keys()
            .all(|name| app.outputs.iter().any(|output| output.name == *name))
    {
        seeddesk_app_ui::inventory::Value::resource(
            "appearance.preferences",
            &serde_json::to_string(&app.draft).expect("appearance preferences serialize"),
            &app.saved.revision.to_string(),
        )
    } else {
        seeddesk_app_ui::inventory::Value::resource("", "", "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::appearance::app::{Key, Page};
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::text::Text;
    use seeddesk_app_ui::inventory::Node;
    use seeddesk_app_widgets::status_line::Words;
    use seeddesk_settings_ui::test_support::inspect::{assert_node_text_value, inventory_by_id};
    use seeddesk_settings_ui::test_support::{
        rect_centre as rc, AppearanceGuard, CTRL, PLAIN, SHIFT,
    };
    use seeddesk_ui::appearance::service::Output;
    use seeddesk_ui::{appearance, TextFieldKey as TF};
    use std::collections::{BTreeMap, BTreeSet};

    fn model() -> App {
        appearance::adopt(appearance::Snapshot::default());
        let (t, m) = (Text::new().unwrap(), Text::monospace().unwrap());
        let mut a = App::model(t, m, appearance::Snapshot::default(), None);
        a.resized(900, 1400);
        a
    }
    fn screens(app: &mut App) {
        let out = |n: &str, x, w, h, selected| Output {
            name: n.into(),
            x,
            y: 0,
            width: w,
            height: h,
            pixel_width: w,
            pixel_height: h,
            scale_percent: 100,
            selected,
        };
        app.outputs = vec![
            out("card1-DP-1", 0, 1920, 1080, true),
            out("card1-DP-2", 1920, 2560, 1440, false),
        ];
    }
    fn point(app: &App, act: Action) -> (f64, f64) {
        let l = layout::compute(app);
        let a = l.controls.iter().find(|c| c.action == act).unwrap().area;
        let pt = (f64::from(a.right() - 4), f64::from(a.centre_y()));
        assert_eq!(l.hit(pt.0, pt.1), Some(act));
        pt
    }
    fn press_at(app: &mut App, act: Action) -> (f64, f64) {
        let (x, y) = point(app, act);
        app.pointer_moved(x, y);
        app.press(x, y);
        (x, y)
    }
    fn click(app: &mut App, act: Action) {
        let (x, y) = press_at(app, act);
        app.release(x, y);
    }
    fn say(app: &mut App, s: &str) {
        app.key(Key::Character, PLAIN, Some(s));
    }
    fn node(app: &App, id: &str) -> Node {
        inventory_by_id(&super::inventory(app, 192), id).clone()
    }
    fn an(app: &App, k: &str) -> Node {
        node(app, &format!("appearance-{k}"))
    }
    fn has(app: &App, k: &str) -> bool {
        let id = format!("appearance-{k}");
        super::inventory(app, 192)
            .nodes
            .iter()
            .any(|n| n.control_id.as_deref() == Some(id.as_str()))
    }
    fn val(app: &App, k: &str, text: &str, a: usize, c: usize) {
        assert_node_text_value(&an(app, k), text, a, c);
    }
    fn hit(
        app: &App,
        r: crate::pages::appearance::geom::Rect,
        sp: &str,
        w: &str,
        i: bool,
    ) -> WidgetInspectionPayload {
        check_probes(1, &[(rc(r), sp, w, i)], |x, y| payload(app, x, y))
            .pop()
            .unwrap()
    }
    fn fields(app: &App) -> BTreeMap<String, Option<bool>> {
        let i = super::inventory(app, 192);
        assert!(i.nodes_complete);
        let mut out = BTreeMap::new();
        for n in i.nodes {
            if n.role == "text-field" {
                assert_eq!(out.insert(n.label, n.interaction.focused), None);
            } else if n.role != choice::ROLE {
                assert_eq!(n.interaction.focused, None);
            }
        }
        out
    }

    #[test]
    fn theme_cards_groups_checkboxes_and_stable_identities() {
        use appearance::theme::{
            repository::{self, AvailableThemes, RepositoryTheme, RepositoryThemes},
            Theme,
        };
        let _reset = AppearanceGuard::reset_to_default();
        let repos = [
            format!("r{}", "a".repeat(63)),
            format!("r{}b", "a".repeat(62)),
        ];
        let ids = [
            format!("t{}", "z".repeat(63)),
            format!("t{}b", "z".repeat(62)),
        ];
        let mut themes = Vec::new();
        for r in &repos {
            for id in &ids {
                let mut theme = Theme::original();
                theme.name.clone_from(id);
                theme.label = format!(
                    "Theme {}{}",
                    r.as_bytes()[63] as char,
                    id.as_bytes()[63] as char
                );
                themes.push(RepositoryTheme {
                    request: None,
                    repository: r.clone(),
                    id: id.clone(),
                    commit: "a".repeat(40),
                    theme,
                });
            }
        }
        let cat = RepositoryThemes {
            schema: repository::CATALOGUE_SCHEMA,
            themes,
        };
        let avail = std::sync::Arc::new(AvailableThemes::of(&cat, None));
        let mut app = model();
        app.page = Page::Appearance;
        app.resized(900, 1800);
        app.adopt_catalogue(avail.clone());
        let mut seen = BTreeSet::new();
        for t in avail.themes.iter().filter(|t| t.repository.is_some()) {
            let act = Action::theme(&t.reference);
            let id = super::control_id(act).unwrap();
            assert!(
                id.len() <= seeddesk_app_ui::inventory::MAX_CONTROL_ID_BYTES
                    && seen.insert(id.clone())
            );
            let want = format!(
                "{} theme · from {}",
                t.theme.label,
                t.repository.as_deref().unwrap()
            );
            assert_eq!(node(&app, &id).label, want);
            let (x, y) = point(&app, act);
            app.press(x, y);
            app.release(x, y);
            assert!(
                app.draft.theme.as_str() == t.reference
                    && node(&app, &id).interaction.checked == Some(true)
            );
            assert_eq!(super::control_id(act).as_deref(), Some(id.as_str()));
        }
        assert_eq!(
            super::control_id(Action::theme("original")).as_deref(),
            Some("appearance-theme-1")
        );

        for (act, k) in [
            (Action::Font, "interface-font"),
            (Action::Mono, "monospace-font"),
        ] {
            let before = an(&app, k);
            click(&mut app, act);
            assert_eq!(before.control_id, an(&app, k).control_id);
        }
        let f0 = an(&app, "interface-font").label;
        click(&mut app, Action::Font);
        assert_ne!(f0, an(&app, "interface-font").label);
        let ts0 = an(&app, "text-size");
        app.activate(Action::TextSize);
        app.key(Key::Up, PLAIN, None);
        let ts1 = an(&app, "text-size");
        assert!(ts0.control_id == ts1.control_id && ts0.label == "100" && ts1.label == "105");

        let mut bg = model();
        screens(&mut bg);
        let sel = |a: &App, k| an(a, k).interaction.selected;
        let chk = |a: &App, k| an(a, k).interaction.checked;
        assert_eq!(
            (sel(&bg, "screen-1"), sel(&bg, "screen-2")),
            (Some(true), Some(false))
        );
        click(&mut bg, Action::Screen(1));
        assert_eq!(
            (sel(&bg, "screen-1"), sel(&bg, "screen-2")),
            (Some(false), Some(true))
        );
        let orig = an(&bg, "background-original");
        let oi = orig.interaction;
        assert!(orig.role == choice::ROLE && orig.label == "Reset to default");
        assert!(oi.checked == Some(true) && oi.selected.is_none() && oi.focused == Some(false));
        assert!(oi.interactive && oi.enabled && oi.supports_press);
        click(&mut bg, Action::Kind(Kind::Solid));
        assert!(
            chk(&bg, "background-original") == Some(false)
                && chk(&bg, "background-solid") == Some(true)
        );
        assert!(!has(&bg, "placement-fill"));

        let all = an(&bg, "all-screens");
        assert!(all.role == "checkbox" && all.label == "Use one background on every screen");
        assert!(all.interaction.checked == Some(false) && all.interaction.selected.is_none());
        click(&mut bg, Action::AllScreens);
        let all2 = an(&bg, "all-screens");
        assert!(all2.label == all.label && all2.interaction.checked == Some(true));

        assert_eq!(chk(&bg, "scope-desktop"), Some(true));
        click(&mut bg, Action::Scope(Scope::Lock));
        let lock = an(&bg, "scope-lock");
        assert!(lock.role == choice::ROLE && lock.label == "Lock screen");
        assert!(lock.interaction.checked == Some(true) && chk(&bg, "scope-desktop") == Some(false));
        assert!(!has(&bg, "all-screens"));
        let fol = an(&bg, "lock-follow");
        assert!(fol.role == "checkbox" && fol.label == "Show the desktop background here too");
        assert_eq!(fol.interaction.checked, Some(true));
        click(&mut bg, Action::LockFollow);
        let fol2 = an(&bg, "lock-follow");
        assert!(fol2.label == fol.label && fol2.interaction.checked == Some(false));
    }

    #[test]
    fn text_size_arrows_utf8_editors_visibility_and_focus_release() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = model();
        click(&mut app, Action::Page(Page::Appearance));
        let sz = an(&app, "text-size");
        assert!(sz.role == "text-field" && sz.label == "100" && app.text_size.text() == "100");
        assert_eq!(sz.value, app.text_size.inventory_value());
        let arr =
            |a: &App, l| find(&super::inventory(a, 192), number_field::ARROW_ROLE, l).interaction;
        let up = arr(&app, number_field::UP_LABEL);
        assert!(
            up.interactive
                && up.enabled
                && up.supports_press
                && arr(&app, number_field::DOWN_LABEL).supports_press
        );
        app.activate(Action::TextSize);
        for _ in 0..4 {
            app.key(Key::PageUp, PLAIN, None);
        }
        assert_eq!(app.text_size.text(), "130");
        let up = arr(&app, number_field::UP_LABEL);
        assert!(!up.enabled && !up.supports_press && arr(&app, number_field::DOWN_LABEL).enabled);
        let sz = an(&app, "text-size");
        assert!(
            sz.label == "130"
                && sz.interaction.focused == Some(true)
                && sz.value == app.text_size.inventory_value()
        );
        let area = layout::compute(&app)
            .controls
            .iter()
            .find(|c| c.action == Action::TextSize)
            .unwrap()
            .area;
        let ans = hit(
            &app,
            app.text_size_layout(area).down,
            "",
            number_field::DOWN_LABEL,
            true,
        );
        let n = ans.nodes.len();
        assert!(ans.nodes[n - 2].role == "text-field" && ans.nodes[n - 2].label == "130");
        assert_eq!(ans.nodes[n - 1].role, number_field::ARROW_ROLE);

        let mut ed = model();
        screens(&mut ed);
        for k in ["image-path", "solid-hex", "preview-field"] {
            assert!(!has(&ed, k));
        }
        click(&mut ed, Action::Kind(Kind::Picture));
        assert!(!ed.choosing() && !has(&ed, "placement-fill"));
        assert!(has(&ed, "image-path") && !has(&ed, "solid-hex"));
        val(&ed, "image-path", "", 0, 0);
        let (x, y) = press_at(&mut ed, Action::Path);
        say(&mut ed, "early");
        assert_eq!(ed.path.text(), "");
        ed.release(x, y);
        say(&mut ed, "é文");
        val(&ed, "image-path", "é文", 5, 5);
        ed.key(Key::Field(TF::Left), SHIFT, None);
        val(&ed, "image-path", "é文", 5, 2);
        ed.key(Key::Field(TF::SelectAll), CTRL, None);
        say(&mut ed, "画像");
        val(&ed, "image-path", "画像", 6, 6);

        click(&mut ed, Action::Kind(Kind::Solid));
        assert!(!has(&ed, "image-path") && has(&ed, "solid-hex"));
        click(&mut ed, Action::Page(Page::Appearance));
        assert!(!has(&ed, "image-path") && !has(&ed, "solid-hex"));
        let b = fields(&ed);
        assert!(b.len() == 3 && b["#74b266"] == Some(false) && b["100"] == Some(false));
        assert!(b.values().all(|f| *f == Some(false)));

        let (p0, h0) = (
            ed.preview_field.text().to_owned(),
            ed.primary_hex.text().to_owned(),
        );
        say(&mut ed, "early");
        assert!(ed.preview_field.text() == p0 && ed.primary_hex.text() == h0);
        let (px, py) = press_at(&mut ed, Action::PreviewField);
        say(&mut ed, "early");
        assert!(ed.preview_field.text() == p0 && fields(&ed)[&p0] == Some(false));
        ed.release(px, py);
        assert!(fields(&ed)[&p0] == Some(true) && fields(&ed)[&h0] == Some(false));
        say(&mut ed, "!");
        let edited = format!("{p0}!");
        assert!(ed.preview_field.text() == edited && fields(&ed)[&edited] == Some(true));
        let (hx, hy) = press_at(
            &mut ed,
            Action::ColorHex(crate::pages::appearance::picker::Target::Primary),
        );
        say(&mut ed, "?");
        let pressed = format!("{edited}?");
        assert!(ed.preview_field.text() == pressed && ed.primary_hex.text() == h0);
        assert!(fields(&ed)[&pressed] == Some(true) && fields(&ed)[&h0] == Some(false));
        ed.release(hx, hy);
        assert!(fields(&ed)[&pressed] == Some(false) && fields(&ed)[&h0] == Some(true));
        ed.key(Key::Field(TF::SelectAll), CTRL, None);
        say(&mut ed, "#1a2b3c");
        val(&ed, "primary-hex", "#1a2b3c", 7, 7);
        ed.key(Key::Escape, PLAIN, None);
        let af = fields(&ed);
        assert!(af.len() == 3 && af.values().all(|f| *f == Some(false)));
        say(&mut ed, "late");
        assert!(ed.preview_field.text() == pressed && ed.primary_hex.text() == "#1a2b3c");

        let orig_lbl = an(&ed, "preview-field").label;
        click(&mut ed, Action::PreviewField);
        ed.key(Key::Field(TF::SelectAll), CTRL, None);
        val(&ed, "preview-field", &pressed, 0, pressed.len());
        say(&mut ed, "é文");
        val(&ed, "preview-field", "é文", 5, 5);
        assert_ne!(an(&ed, "preview-field").label, orig_lbl);
        click(&mut ed, Action::Page(Page::Background));
        assert!(!has(&ed, "preview-field"));
        click(&mut ed, Action::Page(Page::Appearance));
        val(&ed, "preview-field", "é文", 5, 5);
        assert_eq!(an(&ed, "preview-field").interaction.focused, Some(false));
        say(&mut ed, "ignored");
        val(&ed, "preview-field", "é文", 5, 5);
        ed.preview_field.set_secret(true);
        let sec = an(&ed, "preview-field");
        assert!(sec.value.is_none() && !serde_json::to_string(&sec).unwrap().contains("é文"));
        ed.preview_field.set_secret(false);
        assert!(an(&ed, "preview-field").value.is_none());
        ed.busy = true;
        say(&mut ed, "blocked");
        assert!(ed.primary_hex.text() == "#1a2b3c" && !an(&ed, "primary-hex").interaction.enabled);
        ed.notice_details = true;
        let det = super::inventory(&ed, 192);
        let (wins, inside): (Vec<_>, Vec<_>) = det.nodes.iter().partition(|n| n.role == "page");
        assert!(wins.len() == 1 && wins[0].control_id.as_deref() == Some("appearance-window"));
        let bare = |n: &&Node| {
            n.control_id.is_none() && n.value.is_none() && n.interaction.focused.is_none()
        };
        assert!(inside.iter().all(bare));
    }

    #[test]
    fn status_bar_notice_preview_and_busy_probes() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = model();
        let reason = "The image could not be opened.";
        app.notice.say(Words::trouble(reason));
        let l = layout::compute(&app);
        let btn = l
            .controls
            .iter()
            .find(|c| c.action == Action::Notice)
            .unwrap();
        assert_eq!(btn.area, l.status.kept);
        let m = hit(
            &app,
            l.status.message,
            "page/status-bar/text",
            reason,
            false,
        );
        hit(
            &app,
            btn.area,
            "page/status-bar/button",
            "Read message…",
            true,
        );
        assert_eq!(labels(&m)[..2], ["Appearance page", "Status bar"]);
        let i = super::inventory(&app, 192);
        let _ = find(&i, "text", reason);
        let read = find(&i, "button", "Read message…");
        assert_eq!(
            read.parent.map(|p| i.nodes[p].role.as_str()),
            Some("status-bar")
        );

        let (x, y) = point(&app, Action::Notice);
        app.pointer_moved(x, y);
        assert_eq!(app.hovered, Some(Action::Notice));
        click(&mut app, Action::Notice);
        assert!(app.notice_details);
        let rd = layout::compute(&app);
        assert!(rd.status.area.is_empty());
        hit(&app, rd.body, "page/status", reason, false);
        app.key(Key::Escape, PLAIN, None);
        assert!(!app.notice_details);

        app.activate(Action::Kind(Kind::Solid));
        let l = layout::compute(&app);
        assert!(l.status.kept.is_empty() && l.controls.iter().all(|c| c.action != Action::Notice));
        const PREV: &str = "Preview only · Apply to use these choices";
        hit(&app, l.status.message, "page/status-bar/text", PREV, false);
        let _ = find(&super::inventory(&app, 192), "text", PREV);
        app.busy = true;
        hit(
            &app,
            layout::compute(&app).status.message,
            "page/status-bar/text",
            "Preparing your appearance…",
            false,
        );
    }

    #[test]
    fn inventory_complete_across_pages_and_heights() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = model();
        screens(&mut app);
        for page in Page::ALL {
            app.activate(Action::Page(page));
            for h in (560..=1000).step_by(2) {
                app.resized(900, h);
                let l = layout::compute(&app);
                let i = super::inventory(&app, 192);
                assert!(i.nodes_complete, "page {page:?} at {h}px");
                let _ = find(&i, "status-bar", "Status bar");
                hit(&app, l.status.area, "page/status-bar", "", false);
            }
        }
    }
}
