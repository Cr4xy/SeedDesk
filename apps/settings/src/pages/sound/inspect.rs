//! Answers Point-at queries from the same placed layout used by painting and hit-testing. Reported
//! WidgetSource locations must stay consts beside the actual action/layout/paint code (enforced by
//! no_report_names_the_file_the_hierarchy_is_built_in), never defined here.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget::{
    Hierarchy, WidgetInspectionPayload, WidgetRegion, WidgetSource,
};

use crate::pages::sound::app::App;
use crate::pages::sound::layout::{self, Column, Entry, Layout, Look, Piece, Placed, Subject};
use crate::pages::sound::paint;
use crate::service_locale as locale;

/// Answers one query about the point `(x, y)` in surface-local logical pixels.
#[must_use]
pub fn answer(app: &mut App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let layout = app.layout();
    if !layout.window.holds(x, y) {
        return None;
    }
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect(
        locale::text("Sound page"),
        "page",
        false,
        layout.window,
        &[layout::WINDOW_DEFINITION, paint::WINDOW_DRAW],
    );

    if layout.toolbar.holds(x, y) {
        hierarchy.push_rect(
            locale::text("The bar across the top"),
            "toolbar",
            false,
            layout.toolbar,
            &[layout::CHROME_DEFINITION, paint::WINDOW_DRAW],
        );
        let words = seeddesk_app_widgets::tabs::Described {
            list: locale::text("Lists"),
            new_tab: "",
            empty: None,
            placed: layout::CHROME_DEFINITION,
            select: App::ACTION,
            close: None,
            open: None,
        };
        let tabs = layout::tab_strip(layout.tab);
        if layout.tabs.inspect(&mut hierarchy, &tabs, &words, x, y) {
            return hierarchy.finish(x, y);
        }
        if let Some(placed) = under(&layout.chrome, x, y) {
            describe(
                &mut hierarchy,
                placed,
                placed.area,
                layout::CHROME_DEFINITION,
            );
        }
        return hierarchy.finish(x, y);
    }

    if let Some(placed) = under(&layout.chrome, x, y) {
        describe(
            &mut hierarchy,
            placed,
            placed.area,
            layout::CHROME_DEFINITION,
        );
        return hierarchy.finish(x, y);
    }

    if layout
        .notice
        .as_ref()
        .is_some_and(|notice| notice.inspect(&mut hierarchy, x, y, &[layout::WINDOW_DEFINITION]))
    {
        return hierarchy.finish(x, y);
    }

    if layout.status.inspect(
        &mut hierarchy,
        x,
        y,
        &[layout::WINDOW_DEFINITION, layout::STATUS_DEFINITION],
    ) {
        return hierarchy.finish(x, y);
    }

    if layout.bar.press(x, y).is_some() {
        hierarchy.push_rect(
            locale::text("How far down the list is"),
            "scrollbar",
            false,
            layout.bar.track,
            &[layout::WINDOW_DEFINITION, paint::WINDOW_DRAW],
        );
        return hierarchy.finish(x, y);
    }

    if !layout.list.holds(x, y) {
        return hierarchy.finish(x, y);
    }
    hierarchy.push_rect(
        locale::format("The {value} list", &[("value", layout.tab.label())]),
        "list",
        false,
        layout.list,
        &[
            layout::LIST_DEFINITION,
            paint::WINDOW_DRAW,
            Layout::HIT_TEST,
        ],
    );
    let Some(entry) = layout
        .entries
        .iter()
        .find(|entry| visible(entry.area, layout.list).holds(x, y))
    else {
        return hierarchy.finish(x, y);
    };
    hierarchy.push_rect(
        entry.label.clone(),
        panel_role(entry),
        false,
        visible(entry.area, layout.list),
        &[panel_source(entry), paint::PANEL_DRAW, Layout::HIT_TEST],
    );
    if let Some(placed) = under(&entry.pieces, x, y) {
        describe(
            &mut hierarchy,
            placed,
            visible(placed.area, layout.list),
            panel_source(entry),
        );
    }
    hierarchy.finish(x, y)
}

fn visible(area: Rect, list: Rect) -> Rect {
    area.intersect(list)
}

fn under(pieces: &[Placed], x: f64, y: f64) -> Option<&Placed> {
    pieces.iter().find(|placed| placed.area.holds(x, y))
}

fn panel_role(entry: &Entry) -> &'static str {
    match entry.subject {
        Subject::Device(_, _) => "device",
        Subject::Stream(_, _) => "stream",
        Subject::Card(_) => "card",
        Subject::Hardware(_) => "device-controls",
    }
}

fn panel_source(entry: &Entry) -> WidgetSource {
    match entry.subject {
        Subject::Device(_, _) => layout::DEVICE_PANEL,
        Subject::Stream(_, _) => layout::STREAM_PANEL,
        Subject::Card(_) => layout::CARD_PANEL,
        Subject::Hardware(_) => layout::HARDWARE_PANEL,
    }
}

fn describe(hierarchy: &mut Hierarchy, placed: &Placed, region: Rect, owner: WidgetSource) {
    let mut push = |label: &str, interactive: bool, sources: &[WidgetSource]| {
        hierarchy.push(
            label.to_owned(),
            placed.piece.role(),
            interactive,
            WidgetRegion::logical(region),
            sources,
        );
    };
    match &placed.piece {
        Piece::Title(text) | Piece::Badge { text, .. } => {
            push(
                text,
                false,
                &[Column::HEADING_DEFINITION, paint::PIECE_DRAW],
            );
        }
        Piece::Detail(text) => push(text, false, &[owner, paint::PIECE_DRAW]),
        Piece::Caption(text) | Piece::Reading(text) => {
            push(text, false, &[Column::SLIDER_DEFINITION, paint::PIECE_DRAW]);
        }
        Piece::Meter { label, .. } => {
            push(label, false, &[Column::METER_DEFINITION, paint::PIECE_DRAW]);
        }
        Piece::Button { target, label, .. } if target.is_action_row() => push(
            label,
            true,
            &[
                Column::ACTION_ROW_DEFINITION,
                paint::PIECE_DRAW,
                Layout::HIT_TEST,
                App::ACTION,
            ],
        ),
        Piece::Button { target, label, .. } if target.is_sound_switch() => push(
            label,
            true,
            &[
                owner,
                seeddesk_app_widgets::switch::DRAW,
                Layout::HIT_TEST,
                App::ACTION,
            ],
        ),
        Piece::Button { label, .. } => push(
            label,
            true,
            &[
                Column::BUTTON_DEFINITION,
                paint::PIECE_DRAW,
                Layout::HIT_TEST,
                App::ACTION,
            ],
        ),
        Piece::Chip { label, .. } => push(
            label,
            true,
            &[
                Column::CHIP_DEFINITION,
                paint::PIECE_DRAW,
                Layout::HIT_TEST,
                App::ACTION,
            ],
        ),
        Piece::Slider { label, .. } => push(
            label,
            true,
            &[
                Column::SLIDER_DEFINITION,
                seeddesk_app_widgets::slider::DRAW,
                Layout::HIT_TEST,
                App::SLIDER_ACTION,
            ],
        ),
        Piece::Swatch { label, .. } => push(
            label,
            true,
            &[
                Column::SWATCH_DEFINITION,
                seeddesk_app_widgets::colour_picker::swatch::DRAW,
                Layout::HIT_TEST,
                App::ACTION,
            ],
        ),
    }
}

pub fn inventory(app: &mut App, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::{inventory_is_rect as is_rect, inventory_probe as probe};
    let focused = app.focused_subject();
    let layout = app.layout().clone();
    let mut points = Vec::new();
    let window = layout.window;
    probe!(&mut points, window, window, layout.toolbar, layout.list);
    for area in layout
        .status
        .areas()
        .chain(layout.notice.iter().flat_map(|notice| notice.areas()))
    {
        probe!(&mut points, window, area);
    }
    for placed in &layout.chrome {
        probe!(&mut points, window, placed.area);
    }
    for area in layout.tabs.probes() {
        probe!(&mut points, window, area);
    }
    for entry in &layout.entries {
        probe!(&mut points, window, entry.area.intersect(layout.list));
        for placed in &entry.pieces {
            probe!(&mut points, window, placed.area.intersect(layout.list));
        }
    }
    if layout.bar.is_shown() {
        probe!(&mut points, window, layout.bar.track);
        probe!(&mut points, window, layout.bar.thumb);
    }
    seeddesk_app_ui::inventory::collect(
        seeddesk_app_drawing::widget::build_id(),
        max_nodes,
        points,
        |x, y| answer(app, x, y),
        &[],
        |node| {
            let mut state = node.interaction();
            for entry in &layout.entries {
                if node.role == panel_role(entry)
                    && is_rect!(node, visible(entry.area, layout.list))
                {
                    // The panel, rather than one of its gain or mute
                    // controls, is what Up/Down selects as their recipient.
                    state.interactive = true;
                    state.enabled = true;
                    state.focused = Some(focused == Some(entry.subject));
                }
            }
            if let Some(selected) = layout.tabs.selected(node) {
                state.selected = Some(selected);
            }
            for (placed, area) in layout
                .chrome
                .iter()
                .map(|placed| (placed, placed.area))
                .chain(layout.entries.iter().flat_map(|entry| {
                    entry
                        .pieces
                        .iter()
                        .map(|placed| (placed, visible(placed.area, layout.list)))
                }))
            {
                if !is_rect!(node, area) {
                    continue;
                }
                match &placed.piece {
                    Piece::Chip {
                        chosen, enabled, ..
                    } => {
                        state.checked = Some(*chosen);
                        state.enabled(*enabled);
                    }
                    Piece::Swatch { chosen, .. } => state.selected = Some(*chosen),
                    Piece::Button {
                        enabled,
                        look,
                        target,
                        ..
                    } => {
                        state.enabled(*enabled);
                        if target.is_toggle() {
                            state.checked = Some(*look == Look::Engaged);
                        }
                    }
                    Piece::Slider { enabled, .. } => state.enabled(*enabled),
                    _ => {}
                }
            }
            state
        },
    )
}

#[cfg(test)]
mod tests {
    use super::answer;
    use crate::pages::sound::app::{App, Press, TestOperation};
    use crate::pages::sound::fixture::{
        desk_microphone, machine_with_microphone, MICROPHONE_CONNECTION, MICROPHONE_NUMBER,
    };
    use crate::pages::sound::hardware::Report;
    use crate::pages::sound::host::Update;
    use crate::pages::sound::layout::{Piece, Subject, Tab, Target};
    use crate::pages::sound::theme;
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::text::Text;
    use seeddesk_app_drawing::widget::{
        label_of, SceneRect, WidgetInspectionPayload as Payload, WidgetSource,
        WidgetSourcePurpose as P, SCENE_UNITS_PER_PIXEL,
    };
    use seeddesk_app_services::device_controls::{Rgb, Value};
    use seeddesk_app_ui::inventory::{Inventory, Node};
    use seeddesk_settings_ui::test_support::rect_centre as rc;
    use seeddesk_sound::diagnostics::{Signal, Update as TestUpdate};
    use seeddesk_sound::DeviceKind;

    fn window() -> App {
        let mut a = App::new(Text::new().expect("font"));
        a.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        a.describes(Update::Described(Box::new(machine_with_microphone())));
        let applied = [(MICROPHONE_CONNECTION, 0)].into_iter().collect();
        a.hardware_report(Report {
            devices: vec![desk_microphone()],
            applied,
        });
        a
    }
    fn mid(app: &mut App, t: &Target) -> (f64, f64) {
        rc(app.layout().area_of(t).unwrap())
    }
    fn click(app: &mut App, t: &Target) {
        let (x, y) = mid(app, t);
        app.pressed(x, y);
        app.released(x, y);
    }
    fn chk_src(a: &Payload) {
        assert_app_sources(a, pf!("src/pages/sound/"), true);
        let mut srcs = a.nodes.iter().flat_map(|n| &n.sources);
        assert!(srcs.all(|s| !s.path().ends_with("/inspect.rs")));
    }
    fn run(app: &mut App, p: &[Probe<'_>]) -> Vec<Payload> {
        let out = check_probes(1, p, |x, y| answer(app, x, y));
        out.iter().for_each(chk_src);
        out
    }
    fn one(app: &mut App, p: (f64, f64), sp: &str, w: &str, inter: bool) -> Payload {
        run(app, &[(p, sp, w, inter)]).pop().unwrap()
    }
    fn lpt(r: Rect) -> (f64, f64) {
        (f64::from(r.x + 2), f64::from(r.centre_y()))
    }
    fn inv(app: &mut App) -> Inventory {
        super::inventory(app, 256)
    }
    fn by_rect(i: &Inventory, area: Rect) -> &Node {
        let m = |n: &&Node| seeddesk_app_ui::inventory_is_rect!(n, area);
        i.nodes.iter().find(m).unwrap()
    }
    const fn digit(tab: Tab) -> char {
        match tab {
            Tab::Playback => '1',
            Tab::Recording => '2',
            Tab::Outputs => '3',
            Tab::Inputs => '4',
            Tab::Cards => '5',
        }
    }

    #[test]
    fn controls_chrome_wire_schema_status_and_scrolled_clipping() {
        let mut app = window();
        let out0 = Subject::Device(DeviceKind::Output, 0);
        let mute_a = app.layout().area_of(&Target::Mute(out0)).unwrap();
        let vol_a = app.layout().area_of(&Target::Volume(out0)).unwrap();
        let panel = app.layout().entry(out0).unwrap().clone();
        let title_a = panel
            .pieces
            .iter()
            .find(|p| matches!(p.piece, Piece::Title(_)))
            .unwrap()
            .area;
        let list = app.layout().list;
        let st_line = app.layout().status.clone();
        let st_txt = label_of(&st_line.line().message.text);
        let cards = mid(&mut app, &Target::Show(Tab::Cards));
        let empty = (f64::from(list.x + 2), f64::from(list.bottom() - 2));
        let ps = [
            (rc(mute_a), "page/list/device/button!", "Mute", true),
            (rc(vol_a), "page/list/device/slider!", "Volume, 100 %", true),
            (
                lpt(title_a),
                "page/list/device/heading",
                "Built-in Speakers",
                false,
            ),
            (empty, "page/list", "", false),
            (cards, "page/toolbar/tab-list/tab", "Cards", true),
            (lpt(st_line.message), "page/status-bar/text", &st_txt, false),
        ];
        let a = run(&mut app, &ps);
        assert_nested(&a[0]);
        assert_eq!(
            labels(&a[0]),
            [
                "Sound page",
                "The Outputs list",
                "Built-in Speakers",
                "Mute"
            ]
        );
        assert!(a[0].nodes[..3].iter().all(|n| !n.interactive));
        let mb = &a[0].nodes[3];
        let purp: Vec<_> = mb.sources.iter().map(|s| s.purpose).collect();
        let files: Vec<_> = mb.sources.iter().map(WidgetSource::path).collect();
        let want = ["layout.rs", "paint.rs", "layout.rs", "app.rs"]
            .map(|f| format!("{}{f}", pf!("src/pages/sound/")));
        assert!(purp == [P::Definition, P::Draw, P::HitTest, P::Action] && files == want);
        assert_wire_schema(&a[0], 3, SceneRect::from_logical(mute_a), 256 * 1024);
        let enc = assert_wire_schema(&a[1], 3, SceneRect::from_logical(vol_a), 256 * 1024);
        let s = &enc["nodes"][3]["sources"];
        assert!(s[0]["purpose"] == "definition" && s[3]["purpose"] == "action");
        assert!(s[0]["file"].as_str().unwrap().starts_with(pf!("")));
        assert_eq!(a[2].nodes[3].sources.len(), 2);
        assert_eq!(
            labels(&a[4]),
            ["Sound page", "The bar across the top", "Lists", "Cards"]
        );
        assert_eq!(a[5].nodes[1].label, "Status bar");
        assert!(a[5].nodes[2]
            .label
            .starts_with("pulseaudio 16.1 on seedhost"));

        app.key(Press::Letter('4'), false);
        let c = Value::Colour(Rgb::new(255, 0, 128));
        let sw_pt = mid(
            &mut app,
            &Target::HardwareSet(MICROPHONE_NUMBER, "colour".into(), c),
        );
        let sw = one(
            &mut app,
            sw_pt,
            "page/list/device-controls/swatch!",
            "Pink",
            true,
        );
        assert_eq!(
            labels(&sw),
            ["Sound page", "The Inputs list", "Desk Microphone", "Pink"]
        );
        let sp: Vec<_> = sw.nodes[3].sources.iter().map(|s| s.purpose).collect();
        assert!(sw.nodes[..3].iter().all(|n| !n.interactive));
        assert_eq!(sp, [P::Definition, P::Draw, P::HitTest, P::Action]);

        let refusal = "Could not set that volume: the sound server did not allow this.";
        app.describes(Update::Refused(refusal.into()));
        let n_msg = app.layout().notice.clone().unwrap().message;
        one(&mut app, lpt(n_msg), "page/status-bar/text", refusal, false);
        let i = inv(&mut app);
        let _ = (
            find(&i, "text", refusal),
            find(&i, "text", "pulseaudio 16.1*"),
        );
        let gone = "There is no sound server answering.";
        app.describes(Update::Gone(gone.into()));
        let g_msg = app.layout().status.message;
        one(&mut app, lpt(g_msg), "page/status-bar/text", gone, false);
        let _ = find(&inv(&mut app), "text", gone);

        let mut sc = window();
        sc.resize(theme::INITIAL_WIDTH, 300);
        let y = f64::from(sc.layout().list.y + 10);
        sc.pointer_moved(20.0, y);
        sc.wheel(seeddesk_app_widgets::scroll_view::Wheel::notches(1));
        let (list, entry) = (sc.layout().list, sc.layout().entries[0].clone());
        assert!(entry.area.y < list.y);
        let pt = (f64::from(entry.area.x + 4), f64::from(list.y + 2));
        let r = one(&mut sc, pt, "", "", false).nodes[2].region.spans[0].rectangle;
        let u = SCENE_UNITS_PER_PIXEL;
        assert_eq!(r.y, list.y * u);
        assert_eq!(
            Rect::new(r.x / u, r.y / u, r.width / u, r.height / u),
            entry.area.intersect(list)
        );
    }

    #[test]
    fn inventory_controls_sections_and_keyboard_recipient() {
        use crate::activation::{Show, SECTION_INPUTS, SECTION_OUTPUTS};
        let mut app = window();
        let i = super::inventory(&mut app, 128);
        assert_inventory(&i, |x, y| answer(&mut app, x, y));
        for r in ["tab", "button", "slider"] {
            let _ = find(&i, r, "");
        }
        for exp in ["Built-in Speakers", "Screen"] {
            app.key(Press::Down, false);
            let obs = super::inventory(&mut app, 128);
            let is_f = |n: &&Node| n.interaction.focused == Some(true);
            let foc: Vec<_> = obs.nodes.iter().filter(is_f).collect();
            let it = foc[0].interaction;
            assert!(foc.len() == 1 && foc[0].label.contains(exp));
            assert!(it.interactive && !it.supports_press);
        }
        for (sec, ch, oth) in [
            (SECTION_INPUTS, "Inputs", "Outputs"),
            (SECTION_OUTPUTS, "Outputs", "Inputs"),
        ] {
            app.show_section(&Show {
                section: sec.into(),
                device: None,
            });
            let obs = inv(&mut app);
            let a = find(&obs, "tab", ch).interaction.selected;
            let b = find(&obs, "tab", oth).interaction.selected;
            assert_eq!((a, b), (Some(true), Some(false)));
        }
    }

    #[test]
    fn microphone_and_speaker_test_controls_and_revoked_rows() {
        let mut app = window();
        app.resize(theme::INITIAL_WIDTH, 1200);
        app.key(Press::Letter('4'), false);
        click(&mut app, &Target::TestMicrophone(0));
        let ord = app.test_outbox.take().unwrap();
        assert!(matches!(ord.operation, TestOperation::Microphone(d) if d.index == 0));
        app.sound_test_update(ord.token, TestUpdate::Signal(Signal::default()));
        let i0 = super::inventory(&mut app, 128);
        assert_inventory(&i0, |x, y| answer(&mut app, x, y));
        let m = find(&i0, "meter", "*Silence*").interaction;
        assert!(!m.interactive && !m.supports_press);
        let sig = Signal {
            peak: 0.5,
            rms: 0.25,
            frames: 4800,
        };
        app.sound_test_update(ord.token, TestUpdate::Signal(sig));
        let _ = find(&super::inventory(&mut app, 128), "meter", "*Hearing sound*");
        click(&mut app, &Target::StopTest);
        let op = app.test_outbox.take().unwrap().operation;
        assert!(app.test_state().is_none() && matches!(op, TestOperation::Stop));
        app.sound_test_update(ord.token, TestUpdate::Signal(Signal::default()));
        assert!(find_opt(&super::inventory(&mut app, 128), "meter", "").is_none());

        let mut sp = window();
        sp.resize(theme::INITIAL_WIDTH, 1200);
        sp.key(Press::Letter('3'), false);
        let tgt = Target::TestSpeaker(0, 2);
        click(&mut sp, &tgt);
        let ord = sp.test_outbox.take().unwrap();
        assert!(matches!(ord.operation, TestOperation::Speaker(d, 2) if d.index == 0));
        assert_eq!(sp.test_state().unwrap().position, Some(2));
        let area = sp.layout().area_of(&tgt).unwrap();
        let obs = super::inventory(&mut sp, 128);
        assert_eq!(by_rect(&obs, area).interaction.checked, Some(true));

        let held = Target::ChannelGain(0, 1);
        let (x, y) = mid(&mut sp, &held);
        sp.pointer_moved(x, y);
        let area = sp.layout().area_of(&held).unwrap();
        sp.describes(Update::Gone("There is no sound server answering.".into()));
        let l = sp.layout().clone();
        assert_eq!(l.area_of(&held), None);
        let revoked = l.entries.iter().flat_map(|e| &e.pieces).any(|p| {
            p.area == area && matches!(&p.piece, Piece::Slider { target, enabled: false, .. } if target == &held)
        });
        assert!(revoked);
        let sl = by_rect(&super::inventory(&mut sp, 128), area).interaction;
        assert!(!sl.enabled && !sl.supports_press);
        sp.pressed(x, y);
        sp.released(x, y);
        assert!(sp.outbox.is_empty());
    }

    #[test]
    fn out_of_bounds_and_all_tabs_source_grid_sweep() {
        let mut app = window();
        let (w, h) = (theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        assert_oob(w, h, |x, y| answer(&mut app, x, y));
        let mut seen = 0;
        for tab in Tab::ALL {
            app.key(Press::Letter(digit(tab)), false);
            assert_grid((w, h), (7, 5), 0, false, |x, y| {
                let a = answer(&mut app, x, y)?;
                chk_src(&a);
                seen += 1;
                Some(a)
            });
        }
        assert!(seen > 500, "only {seen} answers");
    }
}
