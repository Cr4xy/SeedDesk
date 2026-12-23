//! Drawing only: every position comes from crate::layout (keeping hit-testing and painting
//! identical) and every colour/box from crate::app or crate::theme. Shared UI uses repository
//! widgets; grid glyphs alone use crate::font.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::menu;
use seeddesk_app_widgets::scrollbar;
use seeddesk_app_widgets::status_line::{self, Line, StatusLine};
use seeddesk_app_widgets::tabs;

use crate::app::{App, Control, Grain};
use crate::colour::{contrasting_foreground, Attributes, Palette};
use crate::font::{Face, Weight};
use crate::geom::Rect;
use crate::layout::{self, Dialog, Layout};
use crate::repaint::ink_reach;
use crate::screen::{CursorShape, Screen};
use crate::theme;
use seeddesk_ui::appearance::Ink;
use seeddesk_ui::ButtonState;

/// Buffer-pixel canvas (scale 1): SeedTerm lays out in buffer pixels so cells are whole pixels
/// wide, so rects passed here are already in buffer pixels.
pub fn canvas(bytes: &mut [u8], width: i32, height: i32) -> Canvas<'_> {
    Canvas::new(bytes, width, height, 1)
}

pub fn damaged_canvas(bytes: &mut [u8], width: i32, height: i32, area: Rect) -> Canvas<'_> {
    Canvas::damaged(bytes, width, height, 1, area)
}

pub const WINDOW_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &mut App) {
    let layout = layout::compute(app);
    let palette = theme::palette();
    canvas.clear(palette.background);
    strip(canvas, app, &layout);
    grid(canvas, app, &layout, &palette);
    composition(canvas, app, &layout, &palette);
    if app.flash {
        // Visual bell: intentionally silent rather than audio so it only notifies this window.
        canvas.inked(Ink::Edge, |canvas| {
            canvas.fill_blended(layout.grid, palette.foreground, 0.18);
        });
    }
    scrollbar(canvas, app, &layout);
    if let Some(bar) = layout.search {
        search(canvas, app, bar);
    }
    if let Some(area) = layout.notice {
        notice(canvas, app, area, layout.retry);
    }
    for rect in &layout.inactive {
        canvas.fill_blended(*rect, palette.background, 0.55);
    }
    for tip in layout.link_tooltip.iter().chain(layout.tab_tooltip.iter()) {
        canvas.at_scale(app.scale.max(1), |canvas| {
            tip.paint(canvas, &app.text);
        });
    }
    if let Some(open) = &layout.menu {
        context_menu(canvas, app, open);
    }
    // Drawn last over everything because the close confirmation dialog is modal.
    if let Some(dialog) = &layout.dialog {
        confirm(canvas, app, dialog);
    }
}

pub const MENU_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

fn context_menu(canvas: &mut Canvas, app: &App, open: &layout::Menu) {
    let (lit, pressed) = app
        .menu
        .as_ref()
        .map_or((None, None), |menu| (menu.highlighted, menu.pressed));
    let style = menu::MenuStyle::standard();
    canvas.at_scale(open.scale, |canvas| {
        menu::paint(
            canvas,
            &app.text,
            &open.frame,
            &open.rows,
            lit,
            pressed,
            &style,
            1.0,
        );
    });
}

fn strip(canvas: &mut Canvas, app: &App, layout: &Layout) {
    let scale = app.scale.max(1);
    tabs::paint(
        canvas,
        &app.text,
        &layout.tabs,
        &app.painted_tabs(),
        &theme::tab_strip(scale),
        app.button_state(Control::NewTab),
    );
    // Keep the dragged tab faded in its slot as the return placeholder while a separate surface
    // tracks the pointer.
    let carried = app
        .tabs
        .iter()
        .position(|tab| app.carried == Some(tab.id))
        .and_then(|index| layout.tabs.slot(index));
    if let Some(slot) = carried {
        canvas.fill_blended(slot.visible, theme::role_chrome(), 0.6);
    }
    if let Some(mark) = app.drop_mark {
        drop_mark(canvas, layout, mark, scale);
    }
}

fn drop_mark(canvas: &mut Canvas, layout: &Layout, mark: usize, scale: i32) {
    let rows = layout.tabs.slots.iter().map(|s| s.area).collect::<Vec<_>>();
    if let Some(marker) = seeddesk_app_widgets::reorder::marker_with_thickness(
        seeddesk_app_widgets::reorder::Axis::Horizontal,
        layout.tabs.view,
        &rows,
        mark,
        seeddesk_ui::appearance::metric(2) * scale,
    ) {
        canvas.fill(marker, theme::field_edge_focused());
    }
}

/// Draws the dragged tab as a standalone compositor surface under the pointer, outside any window's
/// layout and hit-testing.
pub fn carried_tab(canvas: &mut Canvas, text: &Text, title: &str, scale: i32) {
    let style = theme::tab_strip(scale);
    let area = Rect::new(
        0,
        0,
        scale * theme::tab_maximum_width(),
        scale * theme::tab_strip_height(),
    );
    let slot = tabs::Slot {
        index: 0,
        area,
        visible: area,
        label: area.inset_xy(style.padding, 0),
        dot: None,
        close: None,
    };
    tabs::paint_tab(
        canvas,
        text,
        &slot,
        &tabs::Tab::new(title).chosen(true),
        &style,
    );
}

pub const DIALOG_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

fn confirm(canvas: &mut Canvas, app: &App, dialog: &Dialog) {
    let Some(asked) = app.confirm.as_ref() else {
        return;
    };
    // Dim rather than hide the terminal behind the close prompt so the running process remains
    // visible.
    let states = [
        app.button_state(Control::ConfirmKeep),
        app.button_state(Control::ConfirmClose),
    ];
    canvas.at_scale(app.scale.max(1), |canvas| {
        dialog::paint(
            canvas,
            &app.text,
            &dialog.frame,
            &layout::spec(asked),
            &dialog::DialogStyle::standard(),
            |index| states[index.min(1)],
        );
    });
}

pub const CELL_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

fn grid(canvas: &mut Canvas, app: &mut App, layout: &Layout, palette: &Palette) {
    let Some(tab) = app.tabs.get(app.active) else {
        return;
    };
    let screen = &tab.screen;
    let size = app.text_size * app.scale.max(1);
    let selection = app.selection.filter(|selection| !selection.is_empty());
    let searching = app.search.bar.is_open();
    let current = app.search.bar.current_index();
    let link = app.link.as_ref();
    let cursor = screen.cursor_position();
    let first = screen.first_visible_row();
    // A window whose keyboard is somewhere else draws an outline instead of a
    // block, which is how a terminal has always said so.
    let show_cursor =
        screen.modes.cursor_visible && app.cursor_on && screen.at_bottom() && app.focused;

    canvas.clipped(layout.grid, |canvas| {
        let painted = canvas.reach();
        let reaches = |area: Rect| !ink_reach(layout, area).intersect(painted).is_empty();
        for row in 0..layout.rows {
            if !reaches(layout.cell_box(row, 0, layout.columns)) {
                continue;
            }
            let Some(line) = screen.visible_line(row) else {
                continue;
            };
            let number = screen.number_of(first + row);
            let hits = if searching {
                app.search.on_line_at(number, line.revision())
            } else {
                &[]
            };
            for column in 0..layout.columns {
                let cell = line.cell(column);
                if cell.is_wide_tail() {
                    continue;
                }
                let width = if column + 1 < line.columns() && line.cell(column + 1).is_wide_tail() {
                    2
                } else {
                    1
                };
                let area = layout.cell_box(row, column, width);
                if !reaches(area) {
                    continue;
                }
                let (mut foreground, mut background) =
                    palette.resolve(cell.style, screen.modes.reverse_video);
                let mut highlight = false;
                if let Some(hit) = hits
                    .iter()
                    .find(|hit| column >= hit.start && column < hit.end)
                {
                    background = if Some(hit.index) == current {
                        find_bar::role_match_current()
                    } else {
                        find_bar::role_match()
                    };
                    highlight = true;
                }
                let selected = selection.is_some_and(|selection| selection.holds(number, column));
                if selected {
                    background = palette.selection;
                    highlight = true;
                }
                let on_cursor = show_cursor
                    && number == screen.number_of(cursor.row)
                    && column <= cursor.column
                    && cursor.column < column + width;
                if on_cursor && screen.modes.cursor_shape == CursorShape::Block {
                    background = palette.cursor;
                    // In high contrast, `Canvas::stamp` keeps text in `Ink::Text`
                    // over the framed `Ink::Fill` block, so keeping the cell's
                    // bright foreground also keeps underlines and box-drawing
                    // inside the cursor cell legible instead of mapping dark
                    // `cursor_text` to black under `Ink::Edge`.
                    if !seeddesk_ui::appearance::high_contrast() {
                        foreground = palette.cursor_text;
                    }
                } else if highlight {
                    foreground = contrasting_foreground(
                        foreground,
                        background,
                        palette.foreground,
                        palette.background,
                    );
                }
                if background != palette.background {
                    canvas.fill(area, background);
                }
                if on_cursor
                    && screen.modes.cursor_shape == CursorShape::Block
                    && seeddesk_ui::appearance::high_contrast()
                {
                    let edge = (app.scale.max(1) * 2)
                        .min(area.width.min(area.height) / 2)
                        .max(1);
                    canvas.stroke(area, edge, palette.cursor);
                }
                // Concealed text is not drawn, except where it is selected:
                // what a copy will take is then what the person can see.
                if cell.style.attributes.holds(Attributes::HIDDEN) && !selected {
                    continue;
                }
                let face = Face {
                    size,
                    weight: if cell.style.attributes.holds(Attributes::BOLD) {
                        Weight::Bold
                    } else {
                        Weight::Regular
                    },
                    italic: cell.style.attributes.holds(Attributes::ITALIC),
                };
                let baseline = area.y + layout.cell.ascent;
                let reach = ink_reach(layout, area);
                // The lines and blocks are drawn out of the cell's own
                // rectangle rather than taken from the font, so that a run of
                // them is one unbroken line at every size.
                if crate::boxdraw::covers(cell.character) {
                    canvas.inked(Ink::Edge, |canvas| {
                        crate::boxdraw::draw(
                            canvas,
                            area,
                            cell.character,
                            foreground,
                            layout.cell.thickness,
                        );
                    });
                } else {
                    canvas.clipped(reach, |canvas| {
                        app.fonts
                            .draw(canvas, area.x, baseline, face, cell.character, foreground);
                    });
                }
                canvas.clipped(reach, |canvas| {
                    app.fonts.marks(
                        canvas,
                        area.x,
                        baseline,
                        face,
                        &line.visible_cluster(column),
                        foreground,
                    );
                });
                let hovered_link =
                    link.is_some_and(|link| link.holds(number, column, line.logical_columns()));
                if cell.style.attributes.holds(Attributes::UNDERLINE) || hovered_link {
                    canvas.inked(Ink::Edge, |canvas| {
                        canvas.fill(
                            Rect::new(
                                area.x,
                                baseline + layout.cell.underline,
                                area.width,
                                layout.cell.thickness,
                            ),
                            foreground,
                        );
                    });
                } else if line.link_at(column) != 0 {
                    // Subtle dotted underline so explicit `OSC 8` links stay discoverable
                    // before Shift-hovering reveals their solid underline and target URI.
                    let y = baseline + layout.cell.underline;
                    let dash = layout.cell.thickness.max(1);
                    let step = dash * 2;
                    canvas.inked(Ink::Edge, |canvas| {
                        let mut x = area.x;
                        while x < area.right() {
                            let w = dash.min(area.right() - x);
                            canvas.fill_blended(Rect::new(x, y, w, dash), foreground, 0.55);
                            x += step;
                        }
                    });
                }
                if cell.style.attributes.holds(Attributes::STRIKETHROUGH) {
                    canvas.inked(Ink::Edge, |canvas| {
                        canvas.fill(
                            Rect::new(
                                area.x,
                                baseline - layout.cell.ascent / 3,
                                area.width,
                                layout.cell.thickness,
                            ),
                            foreground,
                        );
                    });
                }
                if on_cursor && screen.modes.cursor_shape != CursorShape::Block {
                    caret(canvas, area, screen, layout.cell.thickness.max(2), palette);
                }
            }
        }
        // A cursor standing past the last written cell of the row still has to
        // be drawn, and so does one on a window whose grid is wider than the
        // line under it.
        if show_cursor && screen.modes.cursor_shape == CursorShape::Block {
            let row = cursor.row.checked_sub(first);
            if let Some(row) = row.filter(|row| *row < layout.rows) {
                let holds = screen
                    .visible_line(row)
                    .is_some_and(|line| cursor.column < line.columns());
                if !holds {
                    let area = layout.cell_box(row, cursor.column, 1);
                    canvas.fill(area, palette.cursor);
                    if seeddesk_ui::appearance::high_contrast() {
                        let edge = (app.scale.max(1) * 2)
                            .min(area.width.min(area.height) / 2)
                            .max(1);
                        canvas.stroke(area, edge, palette.cursor);
                    }
                }
            }
        }
    });

    if !app.focused && screen.modes.cursor_visible && screen.at_bottom() {
        if let Some(row) = cursor.row.checked_sub(first) {
            if row < layout.rows {
                let line = screen.visible_line(row);
                let column = if cursor.column > 0
                    && line.is_some_and(|line| line.cell(cursor.column).is_wide_tail())
                {
                    cursor.column - 1
                } else {
                    cursor.column
                };
                let width = if line.is_some_and(|line| {
                    column + 1 < line.columns() && line.cell(column + 1).is_wide_tail()
                }) {
                    2
                } else {
                    1
                };
                let area = layout.cell_box(row, column, width);
                canvas.clipped(layout.grid, |canvas| {
                    canvas.stroke(area, app.scale.max(1), palette.cursor);
                });
            }
        }
    }
}

fn caret(canvas: &mut Canvas, area: Rect, screen: &Screen, thickness: i32, palette: &Palette) {
    let shape = match screen.modes.cursor_shape {
        CursorShape::Underline => {
            Rect::new(area.x, area.bottom() - thickness, area.width, thickness)
        }
        _ => Rect::new(area.x, area.y, thickness, area.height),
    };
    canvas.inked(Ink::Edge, |canvas| {
        canvas.fill(shape, palette.cursor);
    });
}

pub const SCROLLBAR_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

fn scrollbar(canvas: &mut Canvas, app: &App, layout: &Layout) {
    let Some(track) = layout.track else {
        return;
    };
    let look = scrollbar::Look::standard().scaled(app.scale);
    layout::bar_of(app, track).inset(1).paint(
        canvas,
        if app.scrollbar_lit() {
            look.lit()
        } else {
            look
        },
    );
}

fn search(canvas: &mut Canvas, app: &App, bar: find_bar::Placed) {
    let states: Vec<(find_bar::Part, ButtonState)> = bar
        .bar
        .parts()
        .into_iter()
        .map(|(part, _)| (part, app.button_state(Control::Search(part))))
        .collect();
    canvas.at_scale(bar.scale, |canvas| {
        find_bar::paint(
            canvas,
            &app.text,
            &bar.bar,
            &app.search.bar,
            &find_bar::Style::standard().at_bottom(),
            |part| {
                states
                    .iter()
                    .find(|(found, _)| *found == part)
                    .map_or(ButtonState::Idle, |(_, state)| *state)
            },
        );
    });
}

pub const NOTICE_DEFINITION: seeddesk_app_drawing::widget::WidgetSource =
    widget_source!(Definition);

#[must_use]
pub fn notice_line(app: &App, area: Rect) -> StatusLine {
    let said = app.status.words().cloned().unwrap_or_default();
    let kept = if app.retry_offered().is_some() {
        layout::retry_room(app)
    } else {
        0
    };
    status_line::lay_out(
        &app.text,
        area,
        Line::new(said).keep(kept),
        &layout::status_style(app.scale),
    )
}

pub const RETRY_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

fn notice(canvas: &mut Canvas, app: &App, area: Rect, retry: Option<Rect>) {
    notice_line(app, area).paint(canvas, &app.text);
    let Some(button) = retry else {
        return;
    };
    // The shared button is drawn in logical pixels, like every shared
    // control, and the notice around it in the buffer's own.
    let scale = app.scale.max(1);
    let logical = Rect::new(
        button.x / scale,
        button.y / scale,
        button.width / scale,
        button.height / scale,
    );
    canvas.at_scale(scale, |canvas| {
        seeddesk_app_widgets::controls::button(
            canvas,
            &app.text,
            logical,
            crate::locale::text("Retry"),
            &seeddesk_app_widgets::controls::ButtonStyle::standard(
                seeddesk_app_widgets::controls::Look::Plain,
            ),
            app.button_state(Control::Retry),
        );
    });
}

pub const SELECTION_DEFINITION: seeddesk_app_drawing::widget::WidgetSource =
    widget_source!(Definition);

#[must_use]
pub fn grain_name(grain: Grain) -> &'static str {
    match grain {
        Grain::Character => crate::locale::text("characters"),
        Grain::Word => crate::locale::text("words"),
        Grain::Line => crate::locale::text("lines"),
    }
}

#[cfg(test)]
mod tests {
    include!("style_gallery.rs");
    use crate::app::App;
    use crate::layout;
    use crate::test_support::{
        app, click_cell, fill_scrollback, point_at_cell, shift, write, CanvasBuffer,
    };
    use crate::theme;
    use seeddesk_app_widgets::find_bar;

    fn painted(app: &mut App) -> (Vec<u8>, i32, i32) {
        let b = CanvasBuffer::paint_app(app);
        (b.bytes, b.width, b.height)
    }
    fn small() -> App {
        app(600, 400)
    }
    fn paint(a: &mut App) -> CanvasBuffer {
        CanvasBuffer::paint_app(a)
    }

    #[test]
    fn paints_background_text_colour_cursor_selection_and_tiny_windows() {
        let (bg, cursor) = (theme::palette().background, theme::palette().cursor);

        let mut a = small();
        let l = layout::compute(&a);
        let empty = paint(&mut a);
        assert_eq!(empty.pixel(l.grid.x + 4, l.grid.bottom() - 4), bg);
        assert_ne!(
            empty.pixel(l.strip.right() - 2, l.strip.y + 2),
            bg,
            "tab strip"
        );
        let empty_ink = empty.ink(l.grid, bg);
        write(&mut a, "hello");
        assert!(paint(&mut a).ink(l.grid, bg) > empty_ink);

        let mut a = small();
        write(&mut a, "\x1b[48;2;10;200;30m \x1b[0m");
        let r = layout::compute(&a).cell_box(0, 0, 1);
        assert_eq!(paint(&mut a).pixel(r.x + 1, r.y + 1), 0xff0a_c81e);

        let mut a = small();
        a.cursor_on = true;
        write(&mut a, "\x1b[3;5H");
        let b = paint(&mut a);
        let l = layout::compute(&a);
        let (at, other) = (l.cell_box(2, 4, 1), l.cell_box(2, 6, 1));
        assert_eq!(b.pixel(at.x + 1, at.y + 1), cursor);
        assert_ne!(b.pixel(other.x + 1, other.y + 1), cursor);
        write(&mut a, "\x1b[?25l");
        assert_ne!(paint(&mut a).pixel(at.x + 1, at.y + 1), cursor);

        let mut a = small();
        write(&mut a, "one two three");
        let l = layout::compute(&a);
        click_cell(&mut a, 0, 4, 2);
        let b = paint(&mut a);
        let (inside, outside) = (l.cell_box(0, 4, 1), l.cell_box(0, 0, 1));
        let sel = theme::palette().selection;
        assert_eq!(b.pixel(inside.x + 1, inside.y + 1), sel);
        assert_ne!(b.pixel(outside.x + 1, outside.y + 1), sel);

        let mut a = small();
        write(&mut a, "shown \x1b[8mWWWW\x1b[0m");
        let concealed = layout::compute(&a).cell_box(0, 7, 1);
        assert_eq!(paint(&mut a).ink(concealed, bg), 0);
        click_cell(&mut a, 0, 7, 2);
        assert!(paint(&mut a).ink(concealed, sel) > 0);

        let mut tiny = App::for_test();
        for (w, h) in [(1, 1), (4, 400), (400, 4), (32, 32)] {
            tiny.resized(w, h);
            let _ = paint(&mut tiny);
        }
    }

    #[test]
    fn wide_glyph_heads_draw_every_cursor_shape_and_the_unfocused_outline() {
        use crate::screen::CursorShape as CS;
        let cursor = theme::palette().cursor;
        for at_margin in [false, true] {
            for shape in [CS::Block, CS::Underline, CS::Bar] {
                let mut a = small();
                let l = layout::compute(&a);
                let col = if at_margin { l.columns - 2 } else { 0 };
                let s = &mut a.tab_mut().expect("tab").screen;
                s.feed(format!("\x1b[1;{}H漢", col + 1).as_bytes());
                if !at_margin {
                    s.feed(b"\x1b[D");
                }
                assert_eq!(s.cursor_position().column, col + 1);
                s.modes.cursor_shape = shape;
                a.cursor_on = true;
                let r = l.cell_box(0, col, 2);
                let b = paint(&mut a);
                let y = if shape == CS::Underline {
                    r.bottom() - 1
                } else {
                    r.y
                };
                assert_eq!(b.pixel(r.x, y), cursor);
                assert_eq!(b.pixel(r.right() - 1, y) == cursor, shape != CS::Bar);
                a.focused = false;
                let b = paint(&mut a);
                for x in [r.x, r.right() - 1] {
                    assert_eq!(
                        (b.pixel(x, r.y), b.pixel(x, r.bottom() - 1)),
                        (cursor, cursor)
                    );
                }
                assert_eq!(
                    a.tab().expect("tab").screen.cursor_position().column,
                    col + 1
                );
            }
        }
    }

    #[test]
    fn paints_close_dialog_links_search_scrollbar_and_scaled_notices() {
        let mut a = small();
        write(&mut a, "output");
        let before = paint(&mut a);
        a.tabs[0].pretend_running = Some("cargo".to_owned());
        a.request_close_window();
        let b = paint(&mut a);
        let l = layout::compute(&a);
        let d = l.dialog.clone().expect("a question");
        let dbg = seeddesk_app_widgets::theme::role_dialog();
        assert_eq!(b.pixel(d.area().x + 20, d.area().y + 4), dbg);
        assert!(b.ink(d.device.title, dbg) > 0 && b.ink(d.device.message, dbg) > 0);
        for ans in [d.keep(), d.close()] {
            assert!(b.ink(ans, dbg) > 0);
        }
        let (cx, cy) = (l.grid.x + 2, l.grid.bottom() - 2);
        let (plain, shaded) = (before.pixel(cx, cy), b.pixel(cx, cy));
        assert!(shaded != plain && shaded != dbg);

        const ADDRESS: &str = "https://example.com";
        let mut a = small();
        write(&mut a, ADDRESS);
        let l = layout::compute(&a);
        let y = l.cell_box(0, 0, 1).y + l.cell.ascent + l.cell.underline;
        let cols = i32::try_from(ADDRESS.len()).unwrap();
        let under = crate::geom::Rect::new(l.grid.x, y, l.cell.advance * cols, l.cell.thickness);
        let beyond = crate::geom::Rect::new(
            l.grid.x + l.cell.advance * (cols + 1),
            y,
            l.cell.advance * 4,
            l.cell.thickness,
        );
        let bg = theme::palette().background;
        let covered = usize::try_from(under.width * under.height).unwrap();
        assert!(paint(&mut a).ink(under, bg) < covered);
        a.set_modifiers(shift());
        point_at_cell(&mut a, 0, 4);
        a.refresh_link();
        let b = paint(&mut a);
        assert_eq!((b.ink(under, bg), b.ink(beyond, bg)), (covered, 0));

        let mut a = small();
        write(&mut a, "apple pie\r\npear\r\napple tart\r\n");
        a.open_search();
        let b = paint(&mut a);
        let bar = layout::compute(&a).search.expect("a search bar");
        let chrome = theme::role_chrome();
        assert_eq!(b.pixel(bar.area.x + 2, bar.area.bottom() - 2), chrome);
        assert!(b.ink(bar.device(bar.bar.close), chrome) > 0);
        a.search.bar.field_mut().insert("apple");
        a.find();
        let b = paint(&mut a);
        let l = layout::compute(&a);
        let px = |r, c| {
            let box_ = l.cell_box(r, c, 1);
            b.pixel(box_.x, box_.y)
        };
        assert_eq!(
            (px(0, 0), px(2, 0)),
            (find_bar::role_match(), find_bar::role_match_current())
        );
        assert!(px(1, 0) != find_bar::role_match() && px(0, 6) != find_bar::role_match());

        let mut a = small();
        fill_scrollback(&mut a, 200, "scrollback\r\n");
        let l = layout::compute(&a);
        let (mx, my) = (l.thumb.centre_x(), l.thumb.centre_y());
        let resting = paint(&mut a);
        let track = l.track.expect("a track");
        a.pointer_moved(f64::from(track.x) + 1.0, f64::from(track.y) + 1.0);
        let pointed = paint(&mut a);
        let std_look = seeddesk_app_widgets::scrollbar::Look::standard();
        assert_eq!(
            (resting.pixel(mx, my), pointed.pixel(mx, my)),
            (std_look.thumb, std_look.lit().thumb)
        );

        let mut a = small();
        a.report("A shell could not be started");
        let b = paint(&mut a);
        let single = layout::compute(&a).notice.expect("a notice");
        assert!(
            b.ink(single, chrome) > 0 && b.pixel(single.right() - 2, single.bottom() - 2) == chrome
        );
        let msg = super::notice_line(&a, single).message;
        let is_red = |c: u32| ((c >> 16) & 0xff) > ((c >> 8) & 0xff) + 40;
        assert!(is_red(seeddesk_app_widgets::theme::role_text_error()));
        assert!((msg.y..msg.bottom()).any(|y| (msg.x..msg.right()).any(|x| is_red(b.pixel(x, y)))));
        a.rescaled(2);
        a.resized(1200, 800);
        let double = layout::compute(&a).notice.expect("a notice");
        assert_eq!(double.height, single.height * 2);
        let laid = super::notice_line(&a, double);
        assert!(paint(&mut a).ink(laid.message, chrome) > 0);
        assert!(laid.message.x >= double.x + layout::status_style(2).padding);
    }

    #[test]
    fn high_contrast_keeps_hidpi_cursor_lines_and_boxdraw_distinct_and_find_readable() {
        use crate::colour::contrast_ratio;
        use crate::screen::CursorShape as CS;
        use seeddesk_ui::appearance::{self, theme::ThemeName, Snapshot};

        let previous = appearance::current();
        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(previous);

        // Dark High Contrast at 2x scale (underline/caret thickness >= 3px).
        let mut dark_hc = Snapshot::default();
        dark_hc.preferences.high_contrast = true;
        appearance::adopt(dark_hc);

        let mut a = app(1200, 800);
        a.rescaled(2);
        a.resized(1200, 800);
        a.zoom(6); // large enough that cell.thickness >= 3
        a.cursor_on = true;
        write(&mut a, "\x1b[4mA\x1b[0m\u{2500}\x1b[4mB\x1b[0m\x1b[1;1H");
        let l = layout::compute(&a);
        assert!(l.cell.thickness >= 3, "test exercises >=3px strokes");
        let bg = paint(&mut a).pixel(l.grid.right() - 2, l.grid.bottom() - 2);
        let b = paint(&mut a);

        // Block cursor has a high-contrast edge frame on Dark HC.
        let c0 = l.cell_box(0, 0, 1);
        assert!(
            contrast_ratio(b.pixel(c0.x, c0.y), bg) >= 7.0,
            "block cursor frame stands clear of dark HC background"
        );
        // Box-drawing line at thickness >= 3 is lifted as Edge, not crushed to Fill.
        let box_cell = l.cell_box(0, 1, 1);
        let box_lit = (box_cell.y..box_cell.bottom())
            .any(|y| contrast_ratio(b.pixel(box_cell.centre_x(), y), bg) >= 7.0);
        assert!(box_lit, "HiDPI box-drawing line stays bright in Dark HC");
        // Underlines at thickness >= 3 stay lifted as Edge both inside and outside the block cursor.
        for cell in [c0, l.cell_box(0, 2, 1)] {
            let u_y = cell.y + l.cell.ascent + l.cell.underline;
            let under_lit =
                (cell.x..cell.right()).any(|x| contrast_ratio(b.pixel(x, u_y), bg) >= 7.0);
            assert!(under_lit, "HiDPI underline stays bright in Dark HC");
        }

        // Bar cursor at thickness >= 3 stays lifted as Edge.
        a.tab_mut().unwrap().screen.modes.cursor_shape = CS::Bar;
        let b = paint(&mut a);
        assert!(contrast_ratio(b.pixel(c0.x, c0.centre_y()), bg) >= 7.0);

        // Light High Contrast (Paper + HC): dark edge/cursor frame on light fill.
        let mut light_hc = Snapshot::default();
        light_hc.preferences.theme = ThemeName::new("paper").unwrap();
        light_hc.preferences.high_contrast = true;
        appearance::adopt(light_hc);
        a.tab_mut().unwrap().screen.modes.cursor_shape = CS::Block;
        let b = paint(&mut a);
        let l_bg = b.pixel(l.grid.right() - 2, l.grid.bottom() - 2);
        assert!(
            contrast_ratio(b.pixel(c0.x, c0.y), l_bg) >= 4.5,
            "block cursor frame stands clear of light HC background"
        );

        // Normal mode: Find current-match highlight flips light foreground to contrasting ink,
        // and colour emojis paint multicoloured pixels.
        appearance::adopt(Snapshot::default());
        let mut plain = small();
        write(&mut plain, "needle 🚀\r\n");
        plain.open_search();
        plain.search.bar.field_mut().insert("needle");
        plain.find();
        let l = layout::compute(&plain);
        let b = paint(&mut plain);
        let match_bg = find_bar::role_match_current();
        let cell = l.cell_box(0, 0, 1);
        let mut max_contrast = 1.0_f64;
        for y in cell.y..cell.bottom() {
            for x in cell.x..cell.right() {
                max_contrast = max_contrast.max(contrast_ratio(b.pixel(x, y), match_bg));
            }
        }
        assert!(
            max_contrast >= 4.5,
            "Find highlight text reaches WCAG AA contrast ({max_contrast:.2})"
        );
        let emoji_box = l.cell_box(0, 7, 2);
        let coloured = (emoji_box.y..emoji_box.bottom()).any(|y| {
            (emoji_box.x..emoji_box.right()).any(|x| {
                let px = b.pixel(x, y);
                px != theme::palette().background
                    && (((px >> 16) & 0xff) != ((px >> 8) & 0xff)
                        || ((px >> 8) & 0xff) != (px & 0xff))
            })
        });
        assert!(
            coloured,
            "emoji paints full colour pixels on the terminal grid"
        );
    }
}

/// One busy frame of the whole window, so that a person or an agent working
/// on it can *look* at it.
///
/// A pixel test says a colour is where it should be; it cannot say the window
/// is well proportioned, that a label is not clipped, or that the tab strip
/// reads as a tab strip. This frame has every kind of thing the window draws
/// in it at once, and like every frame the tests above paint it is written as
/// a PNG when a directory is named for pictures:
///
/// ```sh
/// SEEDDESK_APP_FRAME_DIR=.artifacts/frames/seedterm make -C apps/seedterm unit
/// ```
#[cfg(test)]
mod picture {
    use crate::test_support::{app, point_at_cell, shift, CanvasBuffer};

    #[test]
    fn a_busy_terminal_is_painted_whole() {
        let mut app = app(900, 560);
        app.open_search();
        {
            let screen = &mut app.tab_mut().expect("a tab").screen;
            screen.feed(
                b"\x1b]0;~/projects\x07seedtest@seeddesk:~$ ls -l --color\r\n\
                  \x1b[1;34mprojects\x1b[0m  \x1b[32mrun.sh\x1b[0m  notes.txt\r\n\
                  \x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[4munderlined\x1b[0m \x1b[7mreverse\x1b[0m\r\n\
                  \x1b[38;5;196m256 colour\x1b[0m \x1b[38;2;120;200;255mdirect colour\x1b[0m\r\n",
            );
            screen.feed(
                "Unicode: ह 中 \u{10380} \u{16ea0} \u{1d11e} \u{1f3a8} \u{e0b0} \u{f0001}\r\n"
                    .as_bytes(),
            );
            screen.feed(
                b"\x1b(0lqqqqqqqk\x1b(B  \x1b[31m\xe2\x9c\x98 failed\x1b[0m\r\n\
                  \x1b(0x\x1b(B a box \x1b(0x\x1b(B\r\n\
                  \x1b(0mqqqqqqqj\x1b(B\r\n\
                  read https://example.com/a/page for more\r\n\
                  seedtest@seeddesk:~$ ",
            );
        }
        for _ in 0..3 {
            app.open_detached_tab();
        }
        app.select_tab(0);
        app.search.bar.field_mut().insert("colour");
        app.find();
        app.set_modifiers(shift());
        point_at_cell(&mut app, 8, 10);
        app.refresh_link();
        assert!(app.link.is_some(), "the frame shows no link to look at");

        let buffer = CanvasBuffer::paint_app(&mut app);
        assert!(
            buffer
                .bytes
                .chunks_exact(4)
                .any(|pixel| pixel != [0, 0, 0, 0]),
            "the window drew nothing"
        );
    }
}

/// The engine's candidate text stays over the live cursor, outside the grid
/// model and its copy/search/cell-width machinery.
fn composition(canvas: &mut Canvas, app: &App, layout: &Layout, palette: &Palette) {
    let unicode;
    let preedit = if let Some(preedit) = app.terminal_preedit() {
        preedit
    } else if let Some(text) = app.unicode_preedit.as_ref() {
        let end = i32::try_from(text.len()).unwrap_or(i32::MAX);
        unicode = seeddesk_ui::composition::Preedit {
            text: text.clone(),
            cursor_begin: end,
            cursor_end: end,
        };
        &unicode
    } else {
        return;
    };
    let Some(tab) = app.tab() else {
        return;
    };
    let cursor = tab.screen.cursor_position();
    let Some(row) = cursor.row.checked_sub(tab.screen.first_visible_row()) else {
        return;
    };
    if row >= layout.rows {
        return;
    }
    let scale = app.scale.max(1);
    app.composition_text.set_scale(scale);
    let line = app
        .composition_text
        .layout_line(&preedit.text, app.text_size as f32);
    let cell = layout.cell_box(row, cursor.column, 1);
    let area = Rect::new(
        cell.x,
        cell.y,
        (line.width.ceil() as i32 * scale).max(cell.width),
        app.metrics.height,
    )
    .intersect(layout.grid);
    canvas.clipped(area, |canvas| {
        canvas.fill(area, palette.background);
        if preedit.cursor_begin >= 0 && preedit.cursor_end >= 0 {
            let range = preedit.cursor_begin.min(preedit.cursor_end) as usize
                ..preedit.cursor_begin.max(preedit.cursor_end) as usize;
            for rect in line.selection_rectangles(range) {
                canvas.fill(
                    Rect::new(
                        cell.x + (rect.x * scale as f32).floor() as i32,
                        cell.y,
                        (rect.width * scale as f32).ceil() as i32,
                        cell.height,
                    ),
                    palette.selection,
                );
            }
        }
        canvas.at_scale(scale, |canvas| {
            app.composition_text.draw(
                canvas,
                cell.x / scale,
                (cell.y + app.metrics.ascent) / scale,
                &preedit.text,
                app.text_size as f32,
                palette.foreground,
            );
        });
        canvas.fill(
            Rect::new(area.x, area.bottom() - scale, area.width, scale),
            palette.foreground,
        );
        if preedit.cursor_begin >= 0 {
            let x = line
                .caret_x(seeddesk_ui::text_layout::Caret {
                    byte: preedit.cursor_begin as usize,
                    affinity: seeddesk_ui::text_layout::Affinity::Leading,
                })
                .unwrap_or(0.0);
            canvas.fill(
                Rect::new(
                    cell.x + (x * scale as f32).round() as i32,
                    cell.y,
                    scale,
                    cell.height,
                ),
                palette.cursor,
            );
        }
    });
}
