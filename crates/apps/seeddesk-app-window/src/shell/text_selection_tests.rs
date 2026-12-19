use super::super::test::{TestWindow, ALT, CTRL, NONE};
use super::super::Window;
use super::*;
use crate::test_harness::{open_app, TestApp};
use crate::text::{Align, Text};
use smithay_client_toolkit::seat::keyboard::Keysym;

const SIZE: f32 = 16.0;
const LABEL: &str = "Commit abc123";
const LABEL_BASELINE: i32 = 30;
const BUTTON: Rect = Rect::new(10, 50, 100, 24);
const PATH: &str = "/home/person/projects/seeddesk/notes.txt";
const PATH_AREA: Rect = Rect::new(10, 90, 90, 24);
const GROUND: u32 = 0xffffffff;
const ROW: &str = "a row of a list running on under its scrollbar";
const ROW_BASELINE: i32 = 132;
const SCROLLBAR: Rect = Rect::new(150, 118, 12, 20);

struct Labels {
    text: Text,
    label: String,
    presses: usize,
    releases: usize,
    reacts: bool,
}

impl Labels {
    fn x_after(&self, prefix: &str) -> f64 {
        f64::from(10 + self.text.measure(prefix, SIZE))
    }
}

fn open() -> TestWindow<TestApp<Labels>> {
    open_app(
        "text-selection-fixture",
        Window::new("Labels", 240, 140),
        TestApp::new(Labels {
            text: Text::new().expect("the compiled-in font"),
            label: LABEL.to_owned(),
            presses: 0,
            releases: 0,
            reacts: false,
        })
        .on_paint(|s, _, frame| {
            let mut canvas = frame.canvas();
            canvas.fill(Rect::new(0, 0, 240, 140), GROUND);
            s.text
                .draw(&mut canvas, 10, LABEL_BASELINE, &s.label, SIZE, 0xff000000);
            canvas.control(|canvas| {
                canvas.fill(BUTTON, 0xffc0c0c0);
                s.text
                    .draw_in(canvas, BUTTON, Align::Centre, "Retry", SIZE, 0xff000000);
            });
            s.text
                .draw_in(&mut canvas, PATH_AREA, Align::Left, PATH, SIZE, 0xff000000);
            s.text
                .draw(&mut canvas, 10, ROW_BASELINE, ROW, SIZE, 0xff000000);
            crate::scrollbar::Scrollbar::vertical(SCROLLBAR, 300, 30, 0)
                .paint(&mut canvas, crate::scrollbar::Look::standard());
        })
        .on_pointer(|s, _, _, event| {
            match event.kind {
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } => {
                    s.presses += 1;
                    return s.reacts;
                }
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } => s.releases += 1,
                _ => {}
            }
            false
        }),
    )
}

fn copy<A: Application>(window: &mut TestWindow<A>) -> Option<String> {
    window.chord(CTRL, Keysym::c);
    window.copied_text()
}

#[test]
fn dragging_across_a_label_selects_what_it_crossed_and_ctrl_c_copies_it() {
    let mut window = open();
    let from = window.app().x_after("Commit ");
    let to = window.app().x_after(LABEL) + 4.0;
    let y = f64::from(LABEL_BASELINE - 5);
    window.drag((from, y), (to, y), 4);
    assert_eq!(copy(&mut window).as_deref(), Some("abc123"));
    assert_eq!(
        (window.app().presses, window.app().releases),
        (1, 1),
        "the window had the press it ignored, and its release"
    );
}

#[test]
fn the_selection_is_highlighted_behind_the_chosen_characters() {
    let mut window = open();
    let y = f64::from(LABEL_BASELINE - 5);
    let label = Rect::new(10, LABEL_BASELINE - 14, 100, 18);
    let before = window.frame().count(label, crate::theme::field_selection());
    window.drag((10.0, y), (window.app().x_after(LABEL) + 4.0, y), 4);
    assert!(window.frame().count(label, crate::theme::field_selection()) > before + 100);
}

#[test]
fn a_click_on_a_label_reaches_the_window_when_it_selects_nothing() {
    let mut window = open();
    window.click(20.0, f64::from(LABEL_BASELINE - 5));
    assert_eq!((window.app().presses, window.app().releases), (1, 1));
    assert_eq!(copy(&mut window), None);
}

#[test]
fn a_double_click_selects_a_word_and_still_reaches_the_window() {
    let mut window = open();
    let x = window.app().x_after("Commit ab");
    window.double_click(x, f64::from(LABEL_BASELINE - 5));
    assert_eq!(copy(&mut window).as_deref(), Some("abc123"));
    assert_eq!(window.app().presses, 2);
}

#[test]
fn a_control_keeps_a_plain_drag_and_alt_selects_its_text() {
    let mut window = open();
    let y = f64::from(BUTTON.y + BUTTON.height / 2);
    let width = window.app().text.measure("Retry", SIZE);
    let left = f64::from(BUTTON.x + (BUTTON.width - width) / 2);
    let (from, to) = ((left + 1.0, y), (left + f64::from(width) + 4.0, y));
    window.drag(from, to, 4);
    assert_eq!(window.app().presses, 1, "the control had its press");
    assert_eq!(copy(&mut window), None);
    window.hold(ALT);
    window.drag(from, to, 4);
    window.hold(NONE);
    assert_eq!(copy(&mut window).as_deref(), Some("Retry"));
    assert_eq!(window.app().presses, 1, "the Alt drag was the selection's");
}

#[test]
fn a_shortened_line_copies_its_whole_value() {
    let mut window = open();
    let y = f64::from(PATH_AREA.y + PATH_AREA.height / 2);
    window.drag((12.0, y), (40.0, y), 4);
    assert_eq!(copy(&mut window).as_deref(), Some(PATH));
}

#[test]
fn the_pointer_shows_the_text_cursor_over_selectable_text_only() {
    let mut window = open();
    window.move_to(20.0, f64::from(LABEL_BASELINE - 5));
    assert_eq!(
        window.with(|_, desk| desk.cursor_shape()),
        CursorShape::Text
    );
    window.move_to(20.0, f64::from(BUTTON.y + BUTTON.height / 2));
    assert_eq!(
        window.with(|_, desk| desk.cursor_shape()),
        CursorShape::Default
    );
    window.move_to(200.0, 60.0);
    assert_eq!(
        window.with(|_, desk| desk.cursor_shape()),
        CursorShape::Default
    );
}

#[test]
fn a_selection_is_forgotten_when_its_text_changes_and_survives_unrelated_repaints() {
    let mut window = open();
    let y = f64::from(LABEL_BASELINE - 5);
    window.drag((10.0, y), (window.app().x_after("Commit"), y), 4);
    window.with(|_, desk| {
        let id = desk.windows().next().unwrap();
        desk.damage(id, Damage::Area(Rect::new(150, 120, 10, 10)));
    });
    window.turn();
    assert_eq!(copy(&mut window).as_deref(), Some("Commit"));
    window.with(|app, desk| {
        app.label = "Commit def456".to_owned();
        let id = desk.windows().next().unwrap();
        desk.redraw(id);
    });
    window.turn();
    window.with(|_, desk| desk.input.clipboard.copy("before".to_owned()));
    assert_eq!(copy(&mut window).as_deref(), Some("before"));
}

#[test]
fn a_press_away_from_text_clears_the_selection_and_reaches_the_window() {
    let mut window = open();
    let y = f64::from(LABEL_BASELINE - 5);
    window.drag((10.0, y), (window.app().x_after("Commit"), y), 4);
    window.click(200.0, 60.0);
    assert_eq!(window.app().presses, 2, "the drag's press and the click's");
    window.with(|_, desk| desk.input.clipboard.copy("before".to_owned()));
    assert_eq!(copy(&mut window).as_deref(), Some("before"));
}

#[test]
fn a_drag_on_a_scrollbar_over_text_reaches_the_window() {
    let mut window = open();
    let y = f64::from(ROW_BASELINE - 5);
    assert!(
        window.app().x_after(ROW) > 170.0,
        "the row runs on under the bar"
    );
    window.move_to(30.0, y);
    assert_eq!(
        window.with(|_, desk| desk.cursor_shape()),
        CursorShape::Text
    );
    window.drag((155.0, y), (155.0, y - 20.0), 4);
    assert_eq!(window.app().presses, 1, "the scrollbar had its press");
    window.move_to(155.0, y);
    assert_eq!(
        window.with(|_, desk| desk.cursor_shape()),
        CursorShape::Default
    );
}

#[test]
fn a_window_that_reacts_to_a_press_on_its_text_keeps_the_drag() {
    let mut window = open();
    window.with(|app, _| app.reacts = true);
    let y = f64::from(LABEL_BASELINE - 5);
    window.drag((10.0, y), (window.app().x_after(LABEL) + 4.0, y), 4);
    assert_eq!(window.app().presses, 1);
    assert_eq!(copy(&mut window), None);
    window.hold(ALT);
    window.drag((10.0, y), (window.app().x_after(LABEL) + 4.0, y), 4);
    window.hold(NONE);
    assert_eq!(copy(&mut window).as_deref(), Some(LABEL));
    assert_eq!(
        window.app().presses,
        1,
        "an Alt press is the selection's alone"
    );
}

struct Panel {
    text: Text,
    scroll: i32,
    /// A value the window updates while the person reads it.
    tick: u32,
    own_menu: bool,
}

const RESTART: Rect = Rect::new(10, 6, 120, 28);
const LIST: Rect = Rect::new(10, 40, 200, 60);
const PARAGRAPH: &str = "Every visible text can be selected with the pointer and copied";
const PARAGRAPH_AREA: Rect = Rect::new(10, 120, 130, 80);
const TICK_BASELINE: i32 = 240;

impl Panel {
    fn rows(&self) -> Vec<String> {
        crate::text::wrap(&self.text, PARAGRAPH, PARAGRAPH_AREA.width, SIZE)
    }

    fn row_baseline(&self, index: i32) -> i32 {
        LIST.y + 15 + 20 * index - self.scroll
    }
}

fn open_panel() -> TestWindow<TestApp<Panel>> {
    open_app(
        "text-selection-fixture",
        Window::new("Panel", 300, 260),
        TestApp::new(Panel {
            text: Text::new().expect("the compiled-in font"),
            scroll: 0,
            tick: 1,
            own_menu: false,
        })
        .on_paint(|s, _, frame| {
            let mut canvas = frame.canvas();
            canvas.fill(Rect::new(0, 0, 300, 260), GROUND);
            {
                let _control = canvas.control_area(RESTART);
                canvas.fill(RESTART, 0xffc0c0c0);
                s.text.draw_in(
                    &mut canvas,
                    RESTART,
                    Align::Centre,
                    "Restart",
                    SIZE,
                    0xff000000,
                );
            }
            canvas.clipped(LIST, |canvas| {
                for index in 0..10 {
                    let baseline = s.row_baseline(index);
                    s.text.draw(
                        canvas,
                        LIST.x,
                        baseline,
                        &format!("row {index}"),
                        SIZE,
                        0xff000000,
                    );
                }
            });
            for (index, row) in s.rows().iter().enumerate() {
                let baseline = PARAGRAPH_AREA.y + 15 + 20 * index as i32;
                s.text.draw(
                    &mut canvas,
                    PARAGRAPH_AREA.x,
                    baseline,
                    row,
                    SIZE,
                    0xff000000,
                );
            }
            s.text.draw(
                &mut canvas,
                10,
                TICK_BASELINE,
                &format!("tick {}", s.tick),
                SIZE,
                0xff000000,
            );
        })
        .on_pointer(|s, _, _, event| {
            s.own_menu
                && matches!(
                    event.kind,
                    PointerEventKind::Press {
                        button: BTN_RIGHT,
                        ..
                    }
                )
        }),
    )
}

fn copy_panel(window: &mut TestWindow<TestApp<Panel>>) -> Option<String> {
    copy(window)
}

fn pixels(window: &TestWindow<TestApp<Panel>>, area: Rect) -> Vec<u32> {
    let frame = window.frame();
    (area.y..area.bottom())
        .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
        .map(|(x, y)| frame.at(x, y))
        .collect()
}

fn menu_choice(x: f64, y: f64) -> (f64, f64) {
    let style = crate::menu::MenuStyle::standard();
    (x + 20.0, y + f64::from(style.padding + style.offset) + 6.0)
}

#[test]
fn a_right_click_anywhere_on_a_control_offers_to_copy_its_text() {
    let mut window = open_panel();
    let (x, y) = (f64::from(RESTART.x + 4), f64::from(RESTART.y + 4));
    window.move_to(x, y).press(BTN_RIGHT).release(BTN_RIGHT);
    assert!(
        window.with(|_, desk| desk
            .state(desk.windows().next().unwrap())
            .unwrap()
            .text
            .copy_menu
            .is_some()),
        "the menu opened"
    );
    let (cx, cy) = menu_choice(x, y);
    window.click(cx, cy);
    assert_eq!(window.copied_text().as_deref(), Some("Restart"));
    assert!(window.with(|_, desk| desk
        .state(desk.windows().next().unwrap())
        .unwrap()
        .text
        .copy_menu
        .is_none()));
}

#[test]
fn the_copy_text_menu_answers_enter_and_escape() {
    let mut window = open_panel();
    let (x, y) = (f64::from(RESTART.x + 60), f64::from(RESTART.y + 14));
    window.move_to(x, y).press(BTN_RIGHT).release(BTN_RIGHT);
    window.key(Keysym::Escape);
    window.with(|_, desk| desk.input.clipboard.copy("before".to_owned()));
    assert_eq!(window.copied_text().as_deref(), Some("before"));
    window.move_to(x, y).press(BTN_RIGHT).release(BTN_RIGHT);
    window.key(Keysym::Return);
    assert_eq!(window.copied_text().as_deref(), Some("Restart"));
}

#[test]
fn a_right_click_on_plain_text_or_one_the_window_takes_opens_no_menu() {
    let mut window = open_panel();
    let open = |window: &mut TestWindow<TestApp<Panel>>| {
        window.with(|_, desk| {
            desk.state(desk.windows().next().unwrap())
                .unwrap()
                .text
                .copy_menu
                .is_some()
        })
    };
    window
        .move_to(12.0, f64::from(TICK_BASELINE - 5))
        .press(BTN_RIGHT)
        .release(BTN_RIGHT);
    assert!(!open(&mut window), "plain text is not a control");
    window.with(|app, _| app.own_menu = true);
    window
        .move_to(f64::from(RESTART.x + 4), f64::from(RESTART.y + 4))
        .press(BTN_RIGHT)
        .release(BTN_RIGHT);
    assert!(!open(&mut window), "the window's own menu has the click");
}

#[test]
fn the_window_holds_still_while_a_selection_press_is_held() {
    let mut window = open_panel();
    let tick = Rect::new(10, TICK_BASELINE - 14, 80, 18);
    let before = pixels(&window, tick);
    let y = f64::from(window.app().row_baseline(1) - 5);
    window.move_to(LIST.x as f64, y).press(BTN_LEFT);
    window.with(|app, desk| {
        app.tick = 2;
        let id = desk.windows().next().unwrap();
        desk.redraw(id);
    });
    window.move_to(80.0, y).turn();
    assert_eq!(
        pixels(&window, tick),
        before,
        "the value waits for the release"
    );
    let row = Rect::new(LIST.x, window.app().row_baseline(1) - 14, 40, 18);
    assert!(
        window.frame().colours(row).len() > 2,
        "the selection is laid over the held frame"
    );
    window.release(BTN_LEFT);
    assert_ne!(pixels(&window, tick), before, "and is shown once it ends");
    assert_eq!(copy_panel(&mut window).as_deref(), Some("row 1"));
}

#[test]
fn a_selection_whose_text_changed_while_held_is_dropped_at_the_release() {
    let mut window = open_panel();
    let y = f64::from(TICK_BASELINE - 5);
    window.move_to(10.0, y).press(BTN_LEFT);
    window.with(|app, desk| {
        app.tick = 7;
        let id = desk.windows().next().unwrap();
        desk.redraw(id);
    });
    window.move_to(120.0, y).release(BTN_LEFT);
    window.with(|_, desk| desk.input.clipboard.copy("before".to_owned()));
    assert_eq!(copy_panel(&mut window).as_deref(), Some("before"));
}

#[test]
fn a_selection_keeps_its_line_when_the_list_scrolls_it_away_and_back() {
    let mut window = open_panel();
    let y = f64::from(window.app().row_baseline(1) - 5);
    window.drag((LIST.x as f64, y), (120.0, y), 4);
    for scroll in [20, 60, 120, 0] {
        window.with(|app, desk| {
            app.scroll = scroll;
            let id = desk.windows().next().unwrap();
            desk.redraw(id);
        });
        window.turn();
        assert_eq!(
            copy_panel(&mut window).as_deref(),
            Some("row 1"),
            "scrolled to {scroll}"
        );
    }
}

#[test]
fn a_wrapped_paragraph_copies_without_breaks_where_it_wrapped() {
    let mut window = open_panel();
    let rows = window.app().rows();
    assert!(rows.len() >= 3, "the paragraph wraps: {rows:?}");
    let first = f64::from(PARAGRAPH_AREA.y + 15 - 5);
    let third = f64::from(PARAGRAPH_AREA.y + 15 + 40 - 5);
    window.drag(
        (f64::from(PARAGRAPH_AREA.x), first),
        (f64::from(PARAGRAPH_AREA.right() + 40), third),
        6,
    );
    assert_eq!(
        copy_panel(&mut window).as_deref(),
        Some(rows[..3].join(" ").as_str())
    );
}

/// A window the app presents itself, as a window drawn on the graphics card
/// does when its frame is read back.
struct Presented {
    text: Text,
    /// Lays only a strip of its interface over a new picture from the card,
    /// as a window repainting what changed does.
    partial: bool,
}

#[test]
fn a_decision_follows_its_buffer_through_selection_and_allocation_failure() {
    let mut window = open();
    let id = window.window();
    window.with(|_, desk| desk.declare_host_card(id, true));
    assert!(window.declares_host_card());
    let y = f64::from(LABEL_BASELINE - 5);
    window.move_to(12.0, y).press(BTN_LEFT);
    window.with(|_, desk| desk.declare_host_card(id, false));
    window.move_to(72.0, y).turn();
    assert!(window.declares_host_card());
    window.release(BTN_LEFT);
    window.repaint();
    assert!(!window.declares_host_card());

    window.with(|_, desk| desk.declare_host_card(id, true));
    window.refuse_frame_allocations(true).resize(400, 260);
    assert!(window.drawing_refused());
    window.with(|_, desk| desk.declare_host_card(id, false));
    assert!(window.declares_host_card());
    window.refuse_frame_allocations(false).resize(240, 140);
    assert!(!window.declares_host_card());
}

#[test]
fn sensitive_input_follows_the_buffer_through_a_partial_repaint_and_a_selection_hold() {
    use crate::field::Field;
    use crate::frames::Damage;
    let mut window = open_app(
        "text-selection-fixture",
        Window::new("Sign in", 240, 100),
        TestApp::new((Text::new().unwrap(), true)).on_paint(|s, _, frame| {
            let mut canvas = frame.canvas();
            canvas.clear(GROUND);
            s.0.draw(&mut canvas, 10, LABEL_BASELINE, LABEL, SIZE, 0xff000000);
            if s.1 {
                crate::controls::field_box(
                    &mut canvas,
                    &s.0,
                    BUTTON,
                    crate::controls::field_text_area(BUTTON),
                    &Field::secret(),
                    false,
                    "Password",
                );
            }
        }),
    );
    assert!(window.shows_sensitive_input());
    assert!(!window.declares_host_card());
    assert_eq!(window.shown_lines().len(), 1);
    window.with(|_, desk| {
        let id = desk.windows().next().unwrap();
        desk.damage(id, Damage::Area(Rect::new(0, 0, 240, 40)));
    });
    window.turn();
    assert!(window.shows_sensitive_input());
    let y = f64::from(LABEL_BASELINE - 5);
    window.move_to(12.0, y).press(BTN_LEFT);
    window.with(|s, desk| {
        s.1 = false;
        let id = desk.windows().next().unwrap();
        desk.redraw(id);
    });
    window.move_to(72.0, y).turn();
    assert!(window.shows_sensitive_input());
    window.release(BTN_LEFT);
    window.repaint();
    assert!(!window.shows_sensitive_input());
}

#[test]
fn sensitive_input_survives_a_failed_or_partial_presentation() {
    use crate::field::Field;
    let mut window = open_app(
        "text-selection-fixture",
        Window::new("Sign in", 240, 100).presented(),
        TestApp::new((Text::new().unwrap(), 0u8)).on_present(|s, _, target| match s.1 {
            0 => {
                target.paint(|frame| {
                    crate::controls::disabled_field_box(
                        &mut frame.whole_canvas(),
                        &s.0,
                        BUTTON,
                        crate::controls::field_text_area(BUTTON),
                        &Field::secret(),
                        "",
                    );
                });
            }
            1 => {
                assert!(!target.paint_if(|frame| {
                    frame.whole_canvas().clear(GROUND);
                    false
                }));
            }
            2 => {
                let mut pixels = vec![0; 240 * 100 * 4];
                for y in [0, 90] {
                    crate::canvas::Canvas::damaged(
                        &mut pixels,
                        240,
                        100,
                        1,
                        Rect::new(0, y, 240, 10),
                    )
                    .clear(GROUND);
                }
                target.request_frame();
            }
            _ => {
                target.paint(|frame| frame.whole_canvas().clear(GROUND));
            }
        }),
    );
    assert!(window.shows_sensitive_input());
    for step in 1..=3 {
        window.app_mut().1 = step;
        window.repaint();
        assert_eq!(window.shows_sensitive_input(), step < 3);
    }
}

#[test]
fn text_a_window_presents_itself_is_selectable_too_and_survives_a_partial_present() {
    let mut window = open_app(
        "text-selection-fixture",
        Window::new("Presented", 240, 80).presented(),
        TestApp::new(Presented {
            text: Text::new().expect("the compiled-in font"),
            partial: false,
        })
        .on_present(|s, _, target| {
            let text = &s.text;
            if s.partial {
                let (width, height) = target.pixels();
                let (width, height) = (width as i32, height as i32);
                let mut interface = vec![0; (width * height * 4) as usize];
                let mut canvas = crate::canvas::Canvas::damaged(
                    &mut interface,
                    width,
                    height,
                    target.scale(),
                    Rect::new(0, 60, 240, 20),
                );
                text.draw(&mut canvas, 10, 75, "status", SIZE, 0xff000000);
                target.request_frame();
                return;
            }
            target.paint(|frame| {
                let mut canvas = frame.whole_canvas();
                canvas.fill(Rect::new(0, 0, 240, 80), GROUND);
                text.draw(&mut canvas, 10, LABEL_BASELINE, LABEL, SIZE, 0xff000000);
            });
        }),
    );
    window.with(|app, desk| {
        app.partial = true;
        let id = desk.windows().next().unwrap();
        desk.redraw(id);
    });
    window.turn();
    let to = f64::from(10 + window.app().text.measure(LABEL, SIZE)) + 4.0;
    let y = f64::from(LABEL_BASELINE - 5);
    window.drag((10.0, y), (to, y), 4);
    assert_eq!(copy(&mut window).as_deref(), Some(LABEL));
}

#[test]
fn text_lettered_in_the_pixel_face_is_selectable_too() {
    let mut window = open_app(
        "text-selection-fixture",
        Window::new("Readout", 200, 60),
        TestApp::new(()).on_paint(|_, _, frame| {
            let mut canvas = frame.canvas();
            canvas.fill(Rect::new(0, 0, 200, 60), GROUND);
            crate::pixel_font::draw(&mut canvas, "DEPTH 120 M", 10, 10, 2, 0xff000000);
        }),
    );
    let advance = f64::from(crate::pixel_font::GLYPH_ADVANCE * 2);
    // From the start of "120" to past the end of the line.
    window.drag((10.0 + advance * 6.0 + 1.0, 16.0), (190.0, 16.0), 4);
    assert_eq!(copy(&mut window).as_deref(), Some("120 M"));
}
