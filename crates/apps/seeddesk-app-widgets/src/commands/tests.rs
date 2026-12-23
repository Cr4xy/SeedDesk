use super::*;
use crate::test_harness::{MOD_ALT, MOD_CTRL, MOD_CTRL_SHIFT, MOD_SHIFT};

#[test]
fn changing_command_targets_keep_identity_and_never_reuse_retired_numbers() {
    let mut ids = Identities::with_start(100);
    ids.reconcile([(11, 1100), (12, 1200)]);
    let original = ids.action(&(11, 1100)).unwrap();
    let survivor = ids.action(&(12, 1200)).unwrap();
    ids.reconcile([(12, 1200), (11, 1100)]);
    assert_eq!(ids.action(&(11, 1100)), Some(original));
    assert_eq!(ids.action(&(12, 1200)), Some(survivor));
    ids.reconcile([(12, 1200), (11, 1101)]);
    let replacement = ids.action(&(11, 1101)).unwrap();
    assert_ne!(replacement, original);
    assert_eq!(ids.key(original), None);
    assert_eq!(ids.key(replacement), Some(&(11, 1101)));
    ids.reconcile([(12, 1200), (12, 1200)]);
    assert_eq!(ids.action(&(12, 1200)), None);
    ids.reconcile([(12, 1200)]);
    assert_ne!(ids.action(&(12, 1200)), Some(survivor));
    let mut exhausted = Identities::with_start(DIVIDER_COMMAND - 1);
    exhausted.reconcile(["original"]);
    exhausted.reconcile(["replacement"]);
    assert_eq!(exhausted.action(&"replacement"), None);
    assert_eq!(exhausted.key(DIVIDER_COMMAND - 1), None);
}

#[test]
fn find_commands_keep_the_shared_bars_direction_options_and_f3_ownership() {
    use crate::find_bar::{Asked, FindBar, Offers, Reading, Toggle, Toward};
    let mut bar = FindBar::new()
        .offering(Offers::BOTH)
        .reading(Reading::Upwards)
        .opened_with_shift()
        .f3_only_while_open();
    let symbol = 0xffc0;
    let plain = KeyPress::read(symbol, None, TextFieldModifiers::default());
    assert!(find_commands(&bar, "Find")
        .matching(&plain, symbol)
        .is_none());
    bar.open(Some("word"));
    bar.look(1, "word WORD word");
    let table = find_commands(&bar, "Find");
    assert_eq!(
        table.matching(&plain, symbol).unwrap().action,
        Asked::Step(Toward::Earlier)
    );
    let backwards = KeyPress::read(symbol, None, MOD_SHIFT);
    assert_eq!(
        table.matching(&backwards, symbol).unwrap().action,
        Asked::Step(Toward::Later)
    );
    assert_eq!(
        table.get(Asked::Open).unwrap().tooltip(),
        "Find (Ctrl+Shift+F)"
    );
    assert!(table.get(Asked::Toggle(Toggle::WholeWord)).unwrap().enabled);
    bar.toggle(Toggle::WholeWord);
    assert!(
        find_commands(&bar, "Find")
            .get(Asked::Toggle(Toggle::WholeWord))
            .unwrap()
            .checked
    );
    for entry in table.commands {
        assert_eq!(find_action(find_id(entry.action)), Some(entry.action));
    }
    assert_eq!(find_action(FIND_COMMAND_START + 11), None);
}

#[test]
fn replace_commands_stand_in_the_table_while_the_bar_shows_their_row() {
    use crate::find_bar::{Asked, FindBar, Replacing};
    let replacing = |bar: &FindBar| {
        find_commands(bar, "Find")
            .commands
            .into_iter()
            .filter(|entry| matches!(entry.action, Asked::Replacing(_)))
            .map(|entry| (entry.name.clone(), entry.enabled, entry.action))
            .collect::<Vec<_>>()
    };
    let mut bar = FindBar::new().offering_replace();
    bar.open(Some("word"));
    assert!(replacing(&bar).is_empty());
    bar.open_replace(None);
    bar.look(1, "word word");
    bar.settle_from(0);
    bar.set_replace_ready(true);
    let found = replacing(&bar);
    assert_eq!(
        found
            .iter()
            .map(|(name, enabled, _)| (name.as_str(), *enabled))
            .collect::<Vec<_>>(),
        [
            ("Replace", true),
            ("Replace all", true),
            ("Replace only in the selection", false),
            ("Switch between Find and Replace", true),
        ]
    );
    for (_, _, action) in found {
        assert_eq!(find_action(find_id(action)), Some(action));
    }
    let table = find_commands(&bar, "Find");
    let enter = KeyPress::read(0xff0d, None, TextFieldModifiers::default());
    assert_eq!(
        table.matching(&enter, 0xff0d).unwrap().action,
        Asked::Replacing(Replacing::One)
    );
    let tab = KeyPress::read(0xff09, None, MOD_SHIFT);
    assert_eq!(
        table.matching(&tab, 0xff09).unwrap().action,
        Asked::Replacing(Replacing::SwitchBox)
    );
}

fn table() -> Table<u32> {
    Table::new([
        Command::new(1, "Open", Common::Open)
            .shortcut(Shortcut::letter('o').ctrl())
            .toolbar(),
        Command::new(2, "Save", Common::Save)
            .shortcut(Shortcut::letter('s').ctrl())
            .enabled(false)
            .toolbar(),
        Command::new(3, "Save as", Common::Save)
            .shortcut(Shortcut::letter('s').ctrl().shift())
            .toolbar(),
    ])
}

#[test]
fn window_actions_keep_their_metadata_when_mapped_to_app_ids() {
    let table = Table::new([Command::help(1), Command::about(2)]).map(|id| id + 10);
    let help = table.get(11).unwrap();
    assert_eq!(help.window, Some(WindowAction::Help));
    assert_eq!(help.name, "Help");
    let modifiers = MOD_ALT;
    let (press, symbol) = press(Key::Character, Some("h"), modifiers);
    assert_eq!(table.matching(&press, symbol).unwrap().action, 11);
    assert_eq!(
        table.menu([11])[0].item().unwrap().detail.as_deref(),
        Some("Alt+H, Alt+Shift+H")
    );
    assert_eq!(table.get(12).unwrap().window, Some(WindowAction::About));
}

#[test]
fn a_refreshed_palette_cannot_run_the_new_action_under_a_held_pointer() {
    let mut table = table();
    let mut overlay = Overlay::new().unwrap();
    overlay.open(Mode::Palette);
    let window = Rect::new(0, 0, 800, 600);
    let panel = overlay.panel(window);
    let (x, y) = (f64::from(panel.x + 20), f64::from(panel.y + 90));
    overlay.pointer(&table, window, x, y, Some(true));
    table.commands[0].action = 99;
    assert_eq!(overlay.pointer(&table, window, x, y, Some(false)), None);
    assert_eq!(overlay.mode, Some(Mode::Palette));
    overlay.pointer(&table, window, x, y, Some(true));
    assert_eq!(overlay.pointer(&table, window, x, y, Some(false)), Some(99));
}

#[test]
fn a_toolbar_that_reuses_an_action_for_a_new_name_cancels_the_held_press() {
    let mut table = table();
    let mut overlay = Overlay::new().unwrap();
    let area = ToolbarArea {
        area: Rect::new(0, 0, 800, 32),
        icons_only: false,
    };
    overlay.toolbar_pointer(&table, area, 2.0, 2.0, Some(true));
    table.commands[0].name = "Close".into();
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, Some(false)),
        (true, None)
    );
    overlay.toolbar_pointer(&table, area, 2.0, 2.0, Some(true));
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, Some(false)),
        (true, Some(1))
    );
}

#[test]
fn keys_menus_and_tooltips_share_availability_and_modifiers() {
    let table = table();
    let m = MOD_CTRL;
    let (press, symbol) = press(Key::Character, Some("s"), m);
    let save = table.matching(&press, symbol).unwrap();
    assert_eq!(save.action, 2);
    assert!(!save.enabled);
    assert_eq!(save.tooltip(), "Save (Ctrl+S)");
    assert!(!table.menu([2])[0].choosable());
    let (press, symbol) = super::press(
        Key::Character,
        Some("S"),
        TextFieldModifiers { shift: true, ..m },
    );
    assert_eq!(table.matching(&press, symbol).unwrap().action, 3);
    let (press, symbol) = super::press(
        Key::Character,
        Some("s"),
        TextFieldModifiers { alt: true, ..m },
    );
    assert!(table.matching(&press, symbol).is_none());
}

#[test]
fn a_disabled_command_does_not_hide_an_enabled_one_on_the_same_key() {
    let delete = Shortcut::named(Key::Delete);
    let table = Table::new([
        Command::new(1, "Move to Trash", Common::Delete)
            .shortcut(delete)
            .enabled(false),
        Command::new(2, "Delete permanently", Common::Delete).shortcut(delete),
    ]);
    let (key, symbol) = press(Key::Delete, None, TextFieldModifiers::default());
    assert_eq!(table.matching(&key, symbol).unwrap().action, 2);
    let mut both_disabled = table.clone();
    both_disabled.commands[1].enabled = false;
    let consumed = both_disabled.matching(&key, symbol).unwrap();
    assert_eq!(consumed.action, 1, "the first declared still owns the key");
    assert!(!consumed.enabled);
}

#[test]
fn overflow_keeps_every_command_in_order_and_disabled_items_cannot_run() {
    let table = table();
    let text = Text::new().unwrap();
    let bar = table.toolbar(Rect::new(0, 0, 140, 32), &text);
    assert_eq!(bar.buttons.len(), 1);
    assert_eq!(bar.overflow, vec![2, 3]);
    assert!(bar.more.unwrap().right() <= 140);
    assert!(!bar.overflow_menu(&table)[0].choosable());
    let wide = table.toolbar(Rect::new(0, 0, 800, 32), &text);
    assert!(wide.more.is_none());
    assert!(wide
        .action_at(&table, f64::from(wide.buttons[1].1.x + 1), 1.0)
        .is_none());
}

#[test]
fn overflow_inspection_names_the_command_at_its_actual_hit_rectangle() {
    let table = table();
    let mut overlay = Overlay::new().unwrap();
    let toolbar = ToolbarArea {
        area: Rect::new(0, 0, 140, 32),
        icons_only: false,
    };
    let more = overlay.toolbar(&table, toolbar).more.unwrap();
    let (x, y) = (f64::from(more.centre_x()), f64::from(more.centre_y()));
    overlay.toolbar_pointer(&table, toolbar, x, y, Some(true));
    overlay.toolbar_pointer(&table, toolbar, x, y, Some(false));
    assert_eq!(overlay.mode, Some(Mode::Overflow));
    let window = Rect::new(0, 0, 480, 320);
    let (rows, placed) = overlay.overflow_menu(&table, window);
    for (row, area) in rows.iter().zip(&placed.rows) {
        let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
        let inspected = overlay.inspect(&table, window, x, y).unwrap();
        let items: Vec<_> = inspected
            .nodes
            .iter()
            .filter(|n| n.role == "menu-item")
            .collect();
        if let menu::Row::Item(command) = row {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].label, command.label);
            assert_eq!(items[0].interactive, command.enabled);
            assert_eq!(items[0].region, crate::widget::WidgetRegion::logical(*area));
            assert_eq!(overlay.pointer(&table, window, x, y, Some(true)), None);
            assert_eq!(
                overlay.pointer(&table, window, x, y, Some(false)),
                command.enabled.then_some(command.action)
            );
        } else {
            assert!(items.is_empty());
        }
    }
}

#[test]
fn palette_search_execution_and_help_use_the_same_table() {
    let table = table();
    let mut overlay = Overlay::new().unwrap();
    overlay.open(Mode::Palette);
    overlay.query.insert("save");
    let enter = KeyPress {
        named: Some(Key::Enter),
        ..Default::default()
    };
    assert_eq!(overlay.key(&table, &enter), None, "disabled save");
    overlay.key(
        &table,
        &KeyPress {
            named: Some(Key::Down),
            ..Default::default()
        },
    );
    assert_eq!(overlay.key(&table, &enter), Some(3));
    assert!(overlay.mode.is_none());
    overlay.open(Mode::Shortcuts);
    assert_eq!(overlay.key(&table, &enter), None, "help is read only");
    let mut pixels = vec![0; 480 * 320 * 4];
    overlay.paint(
        &mut Canvas::new(&mut pixels, 480, 320, 1),
        Rect::new(0, 0, 480, 320),
        &table,
    );
    crate::frame_png::keep(&pixels, 480, 320, 1);
    assert!(pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| *pixel != [0, 0, 0, 0]));
    overlay.key(
        &table,
        &KeyPress {
            named: Some(Key::Escape),
            ..Default::default()
        },
    );
    assert!(overlay.mode.is_none());
}

#[test]
fn toolbar_and_overflow_require_a_release_on_the_pressed_control() {
    let table = table();
    let mut overlay = Overlay::new().unwrap();
    let area = ToolbarArea {
        area: Rect::new(0, 0, 140, 32),
        icons_only: false,
    };
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, Some(true)),
        (true, None)
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 40.0, Some(false)),
        (true, None)
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, Some(true)),
        (true, None)
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, Some(false)),
        (true, Some(1))
    );
    let more = overlay.toolbar(&table, area).more.unwrap();
    let (x, y) = (f64::from(more.x + 2), f64::from(more.y + 2));
    overlay.toolbar_pointer(&table, area, x, y, Some(true));
    overlay.toolbar_pointer(&table, area, x, y, Some(false));
    assert_eq!(overlay.mode, Some(Mode::Overflow));
    let window = Rect::new(0, 0, 480, 320);
    let (_, placed) = overlay.overflow_menu(&table, window);
    let rows: Vec<_> = placed.areas().skip(1).collect();
    let disabled = rows[0];
    assert_eq!(
        overlay.pointer(
            &table,
            window,
            f64::from(disabled.x + 2),
            f64::from(disabled.y + 2),
            Some(true)
        ),
        None
    );
    assert_eq!(
        overlay.pointer(
            &table,
            window,
            f64::from(disabled.x + 2),
            f64::from(disabled.y + 2),
            Some(false)
        ),
        None
    );
    assert_eq!(overlay.mode, Some(Mode::Overflow));
    let enabled = rows[1];
    assert_eq!(
        overlay.pointer(
            &table,
            window,
            f64::from(enabled.x + 2),
            f64::from(enabled.y + 2),
            Some(true)
        ),
        None
    );
    assert_eq!(
        overlay.pointer(
            &table,
            window,
            f64::from(enabled.x + 2),
            f64::from(enabled.y + 2),
            Some(false)
        ),
        Some(3)
    );
    assert!(overlay.mode.is_none());
}

#[test]
fn scrolling_reveals_commands_beyond_the_first_screen_and_inventory_matches_the_paint() {
    let mut table =
        Table::new((0..60).map(|i| Command::new(i, format!("Action {i}"), Common::New).toolbar()));
    let mut overlay = Overlay::new().unwrap();
    let window = Rect::new(0, 0, 480, 320);
    overlay.open(Mode::Palette);
    overlay.scroll(&table, 40);
    let mut pixels = vec![0; 480 * 320 * 4];
    overlay.paint(&mut Canvas::new(&mut pixels, 480, 320, 1), window, &table);
    crate::frame_png::keep(&pixels, 480, 320, 1);
    let inventory = overlay.inventory(&table, window, 100);
    assert!(inventory.nodes_complete);
    assert!(inventory.nodes.iter().any(|n| n.label == "Action 40"));
    assert!(!inventory.nodes.iter().any(|n| n.label == "Action 0"));
    assert!(inventory
        .nodes
        .iter()
        .any(|n| n.control_id.as_deref() == Some("commands.query")));
    let before = overlay.scroll.offset();
    overlay.wheel(&table, crate::scroll_view::Wheel::pixels(64.0));
    assert_eq!(
        overlay.selected, 42,
        "touchpad distance uses the row height"
    );
    let tall = Rect::new(0, 0, 480, 480);
    let mut tall_pixels = vec![0; 480 * 480 * 4];
    overlay.paint(
        &mut Canvas::new(&mut tall_pixels, 480, 480, 1),
        tall,
        &table,
    );
    assert!(
        overlay.scroll.offset() <= before,
        "a taller view brings earlier rows back"
    );
    table.commands.truncate(3);
    overlay.paint(
        &mut Canvas::new(&mut tall_pixels, 480, 480, 1),
        tall,
        &table,
    );
    assert_eq!(
        overlay.scroll.offset(),
        0,
        "shorter content fits without a stale offset"
    );
    assert_eq!(
        overlay
            .inventory(&table, tall, 100)
            .nodes
            .iter()
            .filter(|n| n.label.starts_with("Action "))
            .count(),
        3
    );
    assert_eq!(
        overlay.key(
            &table,
            &KeyPress {
                named: Some(Key::Enter),
                ..Default::default()
            }
        ),
        Some(2)
    );
}

#[test]
fn more_is_a_pressable_inspected_control_and_inventory_limits_stay_explicit() {
    let table = table();
    let overlay = Overlay::new().unwrap();
    let area = ToolbarArea {
        area: Rect::new(0, 0, 140, 32),
        icons_only: false,
    };
    let more = overlay.toolbar(&table, area).more.unwrap();
    let inspection = overlay
        .inspect_toolbar(&table, area, f64::from(more.x + 2), 2.0)
        .unwrap();
    let value = serde_json::to_value(inspection).unwrap();
    assert_eq!(
        value["nodes"].as_array().unwrap().last().unwrap()["label"],
        "More commands"
    );
    let merged = overlay
        .toolbar_inventory(None::<serde_json::Value>, &table, area, 100)
        .unwrap();
    assert_eq!(
        merged["nodes_complete"], false,
        "an unobserved app stays unknown"
    );
    assert!(merged["nodes_total"].is_null());
    assert!(merged["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["label"] == "More commands" && n["interaction"]["supports_press"] == true));
    let bounded = overlay
        .toolbar_inventory(None::<serde_json::Value>, &table, area, 1)
        .unwrap();
    assert_eq!(bounded["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(bounded["nodes_complete"], false);
}

#[test]
fn window_command_shortcuts_are_also_declared_once() {
    let table = window_entries();
    let (p, s) = press(Key::Character, Some("P"), MOD_CTRL_SHIFT);
    assert_eq!(table.matching(&p, s).unwrap().opens, Some(Mode::Palette));
    let (p, s) = press(Key::Character, Some("?"), MOD_CTRL_SHIFT);
    assert_eq!(table.matching(&p, s).unwrap().opens, Some(Mode::Shortcuts));
    assert_eq!(
        Shortcut::named(Key::PageDown).ctrl().label(),
        "Ctrl+Page Down"
    );
}

#[test]
fn toolbar_help_uses_the_injected_clock_and_the_same_command_metadata() {
    let table = table();
    let mut overlay = Overlay::new().unwrap();
    let area = ToolbarArea {
        area: Rect::new(0, 0, 800, 32),
        icons_only: false,
    };
    let rect = overlay.toolbar(&table, area).buttons[1].1;
    let pointer = Some((f64::from(rect.x + 2), 2.0));
    let now = Instant::now();
    overlay.toolbar_hover(&table, area, pointer, now);
    assert_eq!(overlay.wait(now), Some(crate::tooltip::DELAY));
    assert!(!overlay.tick(now + crate::tooltip::DELAY - Duration::from_millis(1)));
    assert!(overlay.tick(now + crate::tooltip::DELAY));
    let window = Rect::new(0, 0, 800, 320);
    let mut pixels = vec![0; 800 * 320 * 4];
    overlay.paint(&mut Canvas::new(&mut pixels, 800, 320, 1), window, &table);
    crate::frame_png::keep(&pixels, 800, 320, 1);
    let tip = overlay.tooltip().unwrap();
    assert!(tip.area.y >= rect.bottom());
    let point = overlay
        .inspect_toolbar(
            &table,
            area,
            f64::from(tip.area.x + 2),
            f64::from(tip.area.y + 2),
        )
        .unwrap();
    assert!(point
        .nodes
        .iter()
        .any(|n| n.label == table.get(2).unwrap().tooltip()));
    assert!(overlay.dismiss_help());
    assert!(!overlay.is_visible());
    assert_eq!(overlay.wait(now), None);
}

#[test]
fn contextual_activation_can_ignore_modifiers_without_widening_global_shortcuts() {
    let table = Table::new([
        Command::new(1, "Confirm", Common::Save)
            .shortcut(Shortcut::named(Key::Enter).any_modifiers()),
        Command::new(2, "Save", Common::Save).shortcut(Shortcut::letter('s').ctrl()),
    ]);
    let held = TextFieldModifiers {
        control: true,
        shift: true,
        alt: true,
        logo: true,
    };
    let (key, symbol) = press(Key::Enter, None, held);
    assert_eq!(table.matching(&key, symbol).unwrap().action, 1);
    let (key, symbol) = press(Key::Character, Some("s"), held);
    assert!(table.matching(&key, symbol).is_none());
    assert_eq!(table.get(1).unwrap().tooltip(), "Confirm (Enter)");
    let picker = Shortcut::named(Key::Down).alt().any_modifiers();
    let (key, symbol) = press(Key::Down, None, held);
    assert!(picker.matches(&key, symbol));
    let (key, symbol) = press(Key::Down, None, TextFieldModifiers { alt: false, ..held });
    assert!(
        !picker.matches(&key, symbol),
        "declared modifiers remain required"
    );
}

#[test]
fn zoom_shortcuts_match_the_shared_view_policy_with_every_modifier_combination() {
    for plain in [false, true] {
        let table = zoom_commands(plain);
        for character in ['+', '=', '-', '_', '0', '9'] {
            for flags in 0..16 {
                let modifiers = TextFieldModifiers {
                    control: flags & 1 != 0,
                    shift: flags & 2 != 0,
                    alt: flags & 4 != 0,
                    logo: flags & 8 != 0,
                };
                let symbol = character as u32;
                let text = character.to_string();
                let press = KeyPress::read_as_command(symbol, Some(&text), modifiers);
                assert_eq!(
                    table.matching(&press, symbol).map(|c| c.action),
                    crate::zoom_pan::command(&press, plain),
                    "{character}, modifiers {flags}, plain {plain}",
                );
            }
        }
    }
}

/// A labelled toolbar button draws its icon in the slot before its label, and
/// an icon-only one centres it. The columns two paintings differ in are where
/// the one thing changed between them was drawn, whatever the button's chrome.

#[test]
fn a_labelled_toolbar_button_draws_its_icon_beside_its_label_and_never_over_it() {
    let button = Rect::new(10, 4, 120, 28);
    let text = Text::new().unwrap();
    let paint = |name: &str, icon: Common, icons_only: bool| {
        let table = Table::new([Command::new(1, name, icon).toolbar()]);
        let bar = Toolbar {
            buttons: vec![(1, button)],
            overflow: Vec::new(),
            more: None,
            icons_only,
        };
        let mut pixels = vec![0; 160 * 36 * 4];
        bar.paint(
            &mut Canvas::new(&mut pixels, 160, 36, 1),
            &text,
            &table,
            None,
        );
        crate::frame_png::keep(&pixels, 160, 36, 1);
        pixels
    };
    let changed = |a: &[u8], b: &[u8]| {
        let columns: Vec<i32> = a
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0.iter())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, _)| i as i32 % 160)
            .collect();
        assert!(!columns.is_empty(), "the two paintings are identical");
        (
            *columns.iter().min().unwrap(),
            *columns.iter().max().unwrap(),
        )
    };
    let open = paint("Open", Common::Open, false);
    let icon = changed(&open, &paint("Open", Common::Save, false));
    let label = changed(&open, &paint("Save", Common::Open, false));
    assert!(
        button.x < icon.0 && icon.1 < label.0 && label.1 < button.right(),
        "the icon spans columns {icon:?} and the label {label:?} in the button at {button:?}"
    );
    let centred = changed(
        &paint("Open", Common::Open, true),
        &paint("Open", Common::Save, true),
    );
    let middle = button.x + button.width / 2;
    assert!(
        ((centred.0 + centred.1 + 1) / 2 - middle).abs() <= 1,
        "the icon-only icon spans columns {centred:?} around {middle}"
    );
}

#[test]
fn a_labelled_command_keeps_its_name_on_a_toolbar_of_pictures() {
    let text = Text::new().unwrap();
    let table = |name: &str, labelled: bool| {
        let mut named = Command::new(2, name, Common::Open)
            .toolbar()
            .room_for("Compress");
        named.toolbar_label = labelled;
        Table::new([Command::new(1, "Undo", Common::Undo).toolbar(), named])
    };
    let area = Rect::new(0, 0, 400, 28);
    let bar = table("Extract", true).toolbar_with(area, &text, true);
    assert_eq!(
        bar.buttons[0].1.width, 36,
        "a picture alone stays a picture"
    );
    let size = ButtonStyle::standard(Look::Plain).label_size;
    let named = bar.buttons[1].1;
    assert_eq!(
        named.width,
        (text
            .measure("Compress", size)
            .max(text.measure("Extract", size))
            + 40)
            .max(72)
    );
    assert_eq!(
        table("Compress", true)
            .toolbar_with(area, &text, true)
            .buttons[1]
            .1,
        named,
        "one width whatever it says, so nothing after it moves"
    );
    assert_eq!(
        table("Extract", true).toolbar_width(&text, true),
        named.right() - area.x,
        "the room the whole strip asks for"
    );
    assert_eq!(
        table("Extract", false)
            .toolbar_with(area, &text, true)
            .buttons[1]
            .1
            .width,
        36
    );
    let paint = |name: &str| {
        let table = table(name, true);
        let mut pixels = vec![0; 400 * 28 * 4];
        table.toolbar_with(area, &text, true).paint(
            &mut Canvas::new(&mut pixels, 400, 28, 1),
            &text,
            &table,
            None,
        );
        pixels
    };
    let columns: Vec<i32> = paint("Extract")
        .as_chunks::<4>()
        .0
        .iter()
        .zip(paint("Extend").as_chunks::<4>().0.iter())
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| i as i32 % 400)
        .collect();
    assert!(!columns.is_empty(), "the name is drawn on the button");
    assert!(
        columns
            .iter()
            .all(|x| *x >= named.x + 32 && *x < named.right()),
        "the name stands after the picture, inside the button: {columns:?}"
    );
}

#[test]
fn a_palette_never_selects_or_activates_an_unpainted_partial_row() {
    let table = Table::new((0..20).map(|i| Command::new(i, format!("Command {i}"), Common::New)));
    for (window, last, blank) in [
        (Rect::new(0, 0, 800, 600), 507, 508..512),
        (Rect::new(0, 0, 800, 400), 371, 372..392),
    ] {
        let mut overlay = Overlay::new().unwrap();
        overlay.open(Mode::Palette);
        let mut bytes = vec![0; (window.width * window.height * 4) as usize];
        let mut canvas = Canvas::new(&mut bytes, window.width, window.height, 1);
        overlay.paint(&mut canvas, window, &table);
        let panel = overlay.panel(window);
        let x = f64::from(panel.x + 20);
        let inventory = overlay.inventory(&table, window, 100);
        for y in blank {
            let px = (x * 1024.0) as i32;
            let py = y * 1024;
            assert!(!inventory.nodes.iter().any(|node| {
                node.role == "menu-item"
                    && node.region.spans.iter().any(|span| {
                        let r = &span.rectangle;
                        span.coverage > 0
                            && px >= r.x
                            && px < r.x + r.width
                            && py >= r.y
                            && py < r.y + r.height
                    })
            }));
            let inspection = overlay.inspect(&table, window, x, f64::from(y)).unwrap();
            assert!(inspection.nodes.iter().all(|node| node.role != "menu-item"));
            let selected = overlay.selected;
            assert!(overlay
                .pointer(&table, window, x, f64::from(y), Some(true))
                .is_none());
            assert!(overlay
                .pointer(&table, window, x, f64::from(y), Some(false))
                .is_none());
            assert_eq!(overlay.selected, selected);
            assert!(overlay.row_at(&table, window, x, f64::from(y)).is_none());
        }
        let expected = overlay.choices(&table)[((last - panel.y - 84) / 32) as usize].action;
        overlay.pointer(&table, window, x, f64::from(last), Some(true));
        let activated = overlay.pointer(&table, window, x, f64::from(last), Some(false));
        assert_eq!(activated, Some(expected));
        if window.height == 600 {
            assert_eq!(last, panel.y + 467);
            assert_eq!(activated, Some(overlay.choices(&table)[11].action));
        }
    }
}

#[test]
fn a_press_from_elsewhere_keeps_its_motion_and_release_over_the_toolbar() {
    let table = table();
    let mut overlay = Overlay::new().unwrap();
    let area = ToolbarArea {
        area: Rect::new(0, 0, 140, 32),
        icons_only: false,
    };
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 80.0, Some(true)),
        (false, None)
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, None),
        (false, None),
        "a drag goes on over the toolbar"
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, Some(false)),
        (false, None),
        "and is let go of there"
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, None),
        (true, None),
        "with nothing held the toolbar has the pointer over it"
    );
    overlay.window_button(273, true);
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, None),
        (false, None)
    );
    assert!(overlay.window_button(273, false));
    assert!(!overlay.window_button(273, false));
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 2.0, 2.0, None),
        (true, None)
    );
}

#[test]
fn a_command_disabled_at_the_press_needs_a_fresh_press_once_it_is_enabled() {
    let mut table = table();
    let mut overlay = Overlay::new().unwrap();
    let area = ToolbarArea {
        area: Rect::new(0, 0, 800, 32),
        icons_only: false,
    };
    let save = overlay
        .toolbar(&table, area)
        .buttons
        .iter()
        .find(|(action, _)| *action == 2)
        .map(|(_, rect)| *rect)
        .unwrap();
    let (x, y) = (f64::from(save.x + 2), f64::from(save.y + 2));
    // Toolbar: background work enables Save while the press is held.
    assert_eq!(
        overlay.toolbar_pointer(&table, area, x, y, Some(true)),
        (true, None)
    );
    table.commands[1].enabled = true;
    assert_eq!(
        overlay.toolbar_pointer(&table, area, x, y, Some(false)),
        (true, None)
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, x, y, Some(true)),
        (true, None)
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, x, y, Some(false)),
        (true, Some(2))
    );
    // An unarmed press keeps its release away from the window underneath,
    // even outside the toolbar, and the next gesture starts clean.
    table.commands[1].enabled = false;
    overlay.toolbar_pointer(&table, area, x, y, Some(true));
    table.commands[1].enabled = true;
    assert_eq!(
        overlay.toolbar_pointer(&table, area, x, 80.0, Some(false)),
        (true, None)
    );
    assert_eq!(
        overlay.toolbar_pointer(&table, area, x, 80.0, Some(false)),
        (false, None)
    );
    overlay.toolbar_pointer(&table, area, 790.0, 2.0, Some(true));
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 790.0, 80.0, Some(false)),
        (true, None)
    );
    overlay.toolbar_pointer(&table, area, 790.0, 2.0, Some(true));
    overlay.pointer_left();
    assert_eq!(
        overlay.toolbar_pointer(&table, area, 790.0, 80.0, Some(false)),
        (false, None)
    );

    // Palette: the same row, name and action, enabled between down and up.
    table.commands[1].enabled = false;
    overlay.open(Mode::Palette);
    let window = Rect::new(0, 0, 800, 600);
    let panel = overlay.panel(window);
    let (x, y) = (f64::from(panel.x + 20), f64::from(panel.y + 84 + 32 + 4));
    overlay.pointer(&table, window, x, y, Some(true));
    assert_eq!(overlay.selected, 1, "a disabled row still selects");
    table.commands[1].enabled = true;
    assert_eq!(overlay.pointer(&table, window, x, y, Some(false)), None);
    assert_eq!(overlay.mode, Some(Mode::Palette));
    overlay.pointer(&table, window, x, y, Some(true));
    assert_eq!(overlay.pointer(&table, window, x, y, Some(false)), Some(2));

    // More commands: the overflow rows share the palette's arming rule.
    table.commands[1].enabled = false;
    let narrow = ToolbarArea {
        area: Rect::new(0, 0, 140, 32),
        icons_only: false,
    };
    let more = overlay.toolbar(&table, narrow).more.unwrap();
    let (x, y) = (f64::from(more.x + 2), f64::from(more.y + 2));
    overlay.toolbar_pointer(&table, narrow, x, y, Some(true));
    overlay.toolbar_pointer(&table, narrow, x, y, Some(false));
    assert_eq!(overlay.mode, Some(Mode::Overflow));
    let window = Rect::new(0, 0, 480, 320);
    let (rows, placed) = overlay.overflow_menu(&table, window);
    assert_eq!(rows[0].item().unwrap().action, 2);
    let row = placed.areas().nth(1).unwrap();
    let (x, y) = (f64::from(row.x + 2), f64::from(row.y + 2));
    overlay.pointer(&table, window, x, y, Some(true));
    table.commands[1].enabled = true;
    assert_eq!(overlay.pointer(&table, window, x, y, Some(false)), None);
    assert_eq!(overlay.mode, Some(Mode::Overflow));
    overlay.pointer(&table, window, x, y, Some(true));
    assert_eq!(overlay.pointer(&table, window, x, y, Some(false)), Some(2));
}

#[test]
fn small_touchpad_packets_add_up_to_whole_rows_in_the_palette_and_overflow() {
    use crate::scroll_view::Wheel;
    let table =
        Table::new((0..60).map(|i| Command::new(i, format!("Action {i}"), Common::New).toolbar()));
    let mut overlay = Overlay::new().unwrap();
    overlay.open(Mode::Palette);
    overlay.scroll(&table, 20);
    for _ in 0..32 {
        overlay.wheel(&table, Wheel::pixels(1.0));
    }
    assert_eq!(overlay.selected, 21, "32 one-pixel packets make one row");
    for _ in 0..64 {
        overlay.wheel(&table, Wheel::pixels(-1.0));
    }
    assert_eq!(overlay.selected, 19, "and the same holds upward");
    for _ in 0..8 {
        overlay.wheel(&table, Wheel::pixels(4.0));
        overlay.wheel(&table, Wheel::pixels(-2.0));
    }
    assert_eq!(overlay.selected, 19, "reversals cancel exactly");
    // Their net +16 pixels stay pending: half a row more makes the row,
    // leaving nothing over for the notch below.
    overlay.wheel(&table, Wheel::pixels(16.0));
    assert_eq!(overlay.selected, 20, "reversals keep their sum");

    // A notch moves three rows and forgets the partial stroke before it.
    overlay.wheel(&table, Wheel::pixels(31.0));
    overlay.wheel(&table, Wheel::notches(1));
    assert_eq!(overlay.selected, 23);
    overlay.wheel(&table, Wheel::pixels(1.0));
    assert_eq!(overlay.selected, 23);

    // Arrow navigation and a new query each start a fresh stroke.
    overlay.wheel(&table, Wheel::pixels(30.0));
    overlay.key(
        &table,
        &KeyPress {
            named: Some(Key::Down),
            ..Default::default()
        },
    );
    assert_eq!(overlay.selected, 24);
    overlay.wheel(&table, Wheel::pixels(2.0));
    assert_eq!(overlay.selected, 24);
    overlay.wheel(&table, Wheel::pixels(28.0));
    overlay.query.insert("Action");
    overlay.wheel(&table, Wheel::pixels(4.0));
    assert_eq!(overlay.selected, 24, "residue never moves a different list");

    // Pushing against the end keeps nothing for the way back.
    overlay.key(
        &table,
        &KeyPress {
            named: Some(Key::End),
            ..Default::default()
        },
    );
    assert_eq!(overlay.selected, 59);
    overlay.wheel(&table, Wheel::pixels(40.0));
    assert_eq!(overlay.selected, 59);
    overlay.wheel(&table, Wheel::pixels(-31.0));
    assert_eq!(overlay.selected, 59);
    overlay.wheel(&table, Wheel::pixels(-1.0));
    assert_eq!(overlay.selected, 58);

    // More commands uses its own row height.
    let area = ToolbarArea {
        area: Rect::new(0, 0, 140, 32),
        icons_only: false,
    };
    let more = overlay.toolbar(&table, area).more.unwrap();
    let (x, y) = (f64::from(more.x + 2), f64::from(more.y + 2));
    overlay.toolbar_pointer(&table, area, x, y, Some(true));
    overlay.toolbar_pointer(&table, area, x, y, Some(false));
    assert_eq!(overlay.mode, Some(Mode::Overflow));
    let height = menu::MenuStyle::standard().detail_row_height.max(1);
    for _ in 0..height - 1 {
        overlay.wheel(&table, Wheel::pixels(1.0));
    }
    assert_eq!(overlay.selected, 0);
    overlay.wheel(&table, Wheel::pixels(1.0));
    assert_eq!(overlay.selected, 1);
    overlay.close();
    overlay.open(Mode::Overflow);
    overlay.wheel(&table, Wheel::pixels(f64::from(height - 1)));
    overlay.close();
    overlay.open(Mode::Overflow);
    overlay.wheel(&table, Wheel::pixels(1.0));
    assert_eq!(overlay.selected, 0, "reopening starts a fresh stroke");
}
