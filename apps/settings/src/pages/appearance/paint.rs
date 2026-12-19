use crate::localization::text as t;
use crate::pages::appearance::{
    app::{Action, App, Group, Page, Preview},
    geom::Rect,
    layout,
    picker::Target,
};
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_drawing::{canvas::Canvas, text::Align};
use seeddesk_app_widgets::choice::{self, SegmentedStyle};
use seeddesk_app_widgets::colour_picker::swatch::{self, SwatchStyle};
use seeddesk_app_widgets::colour_picker::{self, opaque};
use seeddesk_app_widgets::controls::{button, ButtonStyle, Look};
use seeddesk_app_widgets::number_field::{self, NumberStyle};
use seeddesk_app_widgets::theme;
use seeddesk_ui::appearance::skin;
use seeddesk_ui::{appearance::Background, ButtonState};

pub const WINDOW_DRAW: crate::pages::appearance::widget::WidgetSource = widget_source!(Draw);
pub const SCREENS_DRAW: crate::pages::appearance::widget::WidgetSource = widget_source!(Draw);
pub const PICKER_DRAW: crate::pages::appearance::widget::WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &mut App) {
    let layout = layout::compute(app);
    canvas.clear(crate::theme::role_background());
    let size = theme::text_size();
    if app.notice_details {
        let notice = layout::notice_text(app, layout.body);
        let row_height = notice.line_height;
        app.text.draw_in(
            canvas,
            Rect::new(
                12,
                8,
                app.width - 24,
                crate::pages::appearance::theme::row_height(),
            ),
            Align::Left,
            t("Appearance message · scroll to read"),
            size,
            theme::role_text(),
        );
        for (index, line) in notice
            .lines
            .iter()
            .skip(app.notice_scroll.within(notice.extent))
            .take(notice.extent.viewport)
            .enumerate()
        {
            let row = Rect::new(
                layout.body.x,
                layout.body.y + index as i32 * row_height,
                layout.body.width,
                row_height,
            );
            app.text.draw_in(
                canvas,
                row,
                Align::Left,
                line,
                size,
                theme::role_text_error(),
            );
        }
        let _control = seeddesk_app_drawing::shown_text::control();
        let close = &layout.controls[0];
        let face = looks::widget()
            .rest(looks::colour(theme::role_button_idle()))
            .edge(1, looks::colour(theme::role_button_edge()))
            .corners(looks::rounded(theme::role_radius()));
        looks::paint(canvas, 1.0, |canvas, theme| {
            skin::button(
                canvas,
                theme,
                looks::area(close.area),
                &face,
                skin::State::REST,
            );
        });
        app.text.draw_in(
            canvas,
            close.area.inset_xy(8, 0),
            Align::Left,
            &close.label,
            size,
            theme::role_text(),
        );
        return;
    }

    tab_strip(canvas, app, &layout);
    canvas.clipped(layout.body, |canvas| {
        for heading in &layout.headings {
            app.text.draw_in(
                canvas,
                heading.area,
                Align::Left,
                &heading.text,
                theme::small_text_size(),
                theme::role_text_muted(),
            );
        }
        if app.page == Page::Background {
            screen_map(canvas, app, &layout, size);
        }
        if let Some((target, square, strip, swatch)) = layout.picker {
            picker(canvas, app, target, square, strip, swatch);
        }
        preview(canvas, app, &layout, size);
    });
    for control in &layout.controls {
        let focused = app.focus == Some(control.action);
        match control.action {
            // The tabs are drawn as a strip above, the screens as the screens
            // they stand for, and the picker inside the body above.
            Action::Page(_)
            | Action::Screen(_)
            | Action::ColorSquare(_)
            | Action::ColorStrip(_) => {}
            action if action.is_check_box() => {
                if focused {
                    canvas.fill_outlined(
                        control.area,
                        theme::role_radius(),
                        1,
                        theme::field_edge_focused(),
                        crate::theme::role_background(),
                    );
                }
                seeddesk_app_widgets::controls::check_box(
                    canvas,
                    &app.text,
                    check_box_area(control.area),
                    &control.label,
                    app.selected(action).unwrap_or(false),
                    app.action_enabled(action),
                );
            }
            Action::Theme(reference) => theme_answer(canvas, app, control, reference, size),
            // A row of answers is one shared segmented row, drawn once, where
            // its first answer stands.
            action if action.group().is_some() => {
                let group = action.group().unwrap();
                if layout
                    .controls
                    .iter()
                    .find(|other| other.action.group() == Some(group))
                    .is_some_and(|first| first.action == action)
                {
                    segmented_row(canvas, app, &layout, group);
                }
            }
            Action::TextSize => number_field::paint(
                canvas,
                &app.text,
                &app.text_size_layout(control.area),
                &app.text_size,
                number_field::Look {
                    enabled: !app.editing_blocked(),
                    focused,
                    hovered: app.text_size_hovered,
                    pressed: app.text_size_pressed,
                },
                &NumberStyle::standard(),
            ),
            action => {
                if let Some(field) = app.field_of(action) {
                    let hint = if action == Action::Path {
                        t("Picture file")
                    } else {
                        ""
                    };
                    seeddesk_app_widgets::controls::field_box(
                        canvas,
                        &app.text,
                        control.area,
                        control.area.inset_xy(8, 0),
                        field,
                        focused,
                        hint,
                    );
                } else {
                    let selected =
                        app.selected(action).unwrap_or(false) || matches!(action, Action::Apply);
                    let look = if selected { Look::Primary } else { Look::Plain };
                    button(
                        canvas,
                        &app.text,
                        control.area,
                        &control.label,
                        &ButtonStyle {
                            label_size: size,
                            ..ButtonStyle::standard(look)
                        }
                        .focused(focused),
                        app.button_state(action),
                    );
                }
            }
        }
    }
    layout.status.paint(canvas, &app.text);
}

fn theme_answer(
    canvas: &mut Canvas,
    app: &App,
    control: &layout::Control,
    reference: super::app::ThemeChoice,
    size: f32,
) {
    let samples = app.theme_samples();
    let Some(sample) = samples.iter().find(|sample| sample.reference == reference) else {
        return;
    };
    let chosen = app.selected(control.action) == Some(true);
    let style = ButtonStyle {
        label_size: size,
        ..ButtonStyle::standard(if chosen { Look::Primary } else { Look::Plain })
    }
    .focused(app.focus == Some(control.action));
    let state = app.button_state(control.action);
    seeddesk_app_widgets::controls::marked_button(
        canvas,
        control.area,
        &style,
        state,
        |canvas, room, ink| {
            let height = if sample.source.is_some() {
                (room.height - 6)
                    .min(seeddesk_ui::appearance::metric(38))
                    .max(4)
            } else {
                (room.height - 6).max(4)
            };
            let window = Rect::new(
                room.x,
                room.y + (room.height - height) / 2,
                (height * 2).min(room.width / 2),
                height,
            );
            if window.width > 6 {
                canvas.fill(window, sample.page);
                let chrome =
                    Rect::new(window.x, window.y, window.width, (window.height / 4).max(1));
                canvas.fill(chrome, sample.chrome);
                let mark = (chrome.height - 2).max(1);
                canvas.fill(
                    Rect::new(chrome.right() - mark - 2, chrome.y + 1, mark, mark),
                    sample.accent,
                );
                let panel = Rect::new(
                    window.x + window.width / 10,
                    chrome.bottom() + window.height / 8,
                    window.width - window.width / 5,
                    window.bottom() - chrome.bottom() - window.height / 4,
                );
                canvas.fill(panel, sample.panel_edge);
                canvas.fill(panel.inset_xy(1, 1), sample.panel);
                let line = (panel.height / 5).max(1);
                canvas.fill(
                    Rect::new(panel.x + 3, panel.y + line, panel.width * 3 / 5, line),
                    sample.text,
                );
                let row = Rect::new(panel.x + 1, panel.y + line * 3, panel.width - 2, line * 2);
                canvas.fill(row, sample.selection);
                canvas.fill(
                    Rect::new(row.x + 2, row.y + line / 2, row.width / 2, line.max(1)),
                    sample.muted,
                );
            }
            let words = Rect::new(
                window.right() + 8,
                room.y,
                (room.right() - window.right() - 8).max(1),
                room.height,
            );
            if let Some(source) = &sample.source {
                let title_height = words.height * 2 / 3;
                let lines = seeddesk_app_drawing::text::wrap_lines(
                    &app.text,
                    &sample.label,
                    words.width,
                    size,
                    2,
                );
                let line_height = app.text.line_height(size);
                let start = words.y + (title_height - lines.len() as i32 * line_height).max(0) / 2;
                for (index, line) in lines.iter().enumerate() {
                    app.text.draw_in(
                        canvas,
                        Rect::new(
                            words.x,
                            start + index as i32 * line_height,
                            words.width,
                            line_height,
                        ),
                        Align::Left,
                        line,
                        size,
                        ink,
                    );
                }
                app.text.draw_in(
                    canvas,
                    Rect::new(
                        words.x,
                        words.y + title_height,
                        words.width,
                        words.height - title_height,
                    ),
                    Align::Left,
                    &crate::localization::message("theme-source", &[("source", source)]),
                    size * 0.85,
                    ink,
                );
            } else {
                app.text
                    .draw_in(canvas, words, Align::Left, &sample.label, size, ink);
            }
        },
    );
}

fn segmented_row(canvas: &mut Canvas, app: &App, layout: &layout::Layout, group: Group) {
    let answers: Vec<&layout::Control> = layout
        .controls
        .iter()
        .filter(|control| control.action.group() == Some(group))
        .collect();
    let areas: Vec<Rect> = answers.iter().map(|answer| answer.area).collect();
    let labels: Vec<&str> = answers.iter().map(|answer| answer.label.as_str()).collect();
    let row = areas
        .iter()
        .fold(Rect::EMPTY, |row, answer| row.union(*answer));
    let chosen = answers
        .iter()
        .position(|answer| app.selected(answer.action) == Some(true));
    let focused = app.focus.and_then(Action::group) == Some(group);
    choice::segmented_in(
        canvas,
        &app.text,
        row,
        &areas,
        &labels,
        chosen,
        |index| app.button_state(answers[index].action),
        &SegmentedStyle::standard().focused(focused),
    );
}

pub fn notice_in_full(app: &App) -> &str {
    app.notice
        .words()
        .map_or(t("No message."), |words| words.text.as_str())
}

/// Where a box and its words are drawn inside their row: far enough in that
/// the edge drawn around the row while it has the keyboard does not cross it.
fn check_box_area(row: Rect) -> Rect {
    row.inset_xy(6, 0)
}

fn screen_map(canvas: &mut Canvas, app: &App, layout: &layout::Layout, size: f32) {
    let map = &layout.screens;
    if map.area.is_empty() {
        return;
    }
    let plate = looks::widget()
        .rest(looks::colour(theme::role_chrome()))
        .corners(looks::rounded(seeddesk_ui::appearance::theme::with(|t| {
            t.shape.settings.page_appearance_map_radius
        })));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(map.area),
            &plate,
            skin::State::REST,
        );
    });
    if map.tiles.is_empty() {
        app.text.draw_in(
            canvas,
            map.area,
            Align::Centre,
            t("No screens were reported."),
            size,
            theme::role_text_muted(),
        );
        return;
    }
    for (index, tile) in map.tiles.iter().enumerate() {
        let _control = seeddesk_app_drawing::shown_text::control();
        let action = Action::Screen(index);
        let chosen = app.all || app.selected(action).unwrap_or(false);
        let hovered = app.hovered == Some(action) && !app.editing_blocked();
        let face = if chosen {
            seeddesk_ui::appearance::color(
                theme::role_tile_hovered(),
                seeddesk_ui::appearance::Role::ActiveControl,
            )
        } else if hovered {
            theme::role_tile_hovered()
        } else {
            theme::role_tile()
        };
        let edge = if chosen {
            seeddesk_ui::appearance::color(
                theme::role_text_strong(),
                seeddesk_ui::appearance::Role::Accent,
            )
        } else {
            theme::role_tile_edge()
        };
        let plate = looks::widget()
            .rest(looks::colour(face))
            .edge(if chosen { 2 } else { 1 }, looks::colour(edge))
            .corners(looks::rounded(theme::role_radius()));
        looks::paint(canvas, 1.0, |canvas, theme| {
            skin::card(
                canvas,
                theme,
                looks::area(*tile),
                &plate,
                skin::State::REST.selected(chosen).hovered(hovered),
            );
        });
        if app.focus == Some(action) {
            canvas.fill_outlined(
                tile.inset_xy(3, 3),
                seeddesk_ui::appearance::theme::with(|t| {
                    t.shape.settings.page_appearance_focus_radius
                }),
                1,
                theme::field_edge_focused(),
                face,
            );
        }
        let label = Rect::new(
            tile.x,
            tile.centre_y() - app.text.line_height(size),
            tile.width,
            app.text.line_height(size) + 2,
        );
        app.text.draw_in(
            canvas,
            label,
            Align::Centre,
            &format!("{}", index + 1),
            size,
            if chosen {
                theme::role_text_strong()
            } else {
                theme::role_text()
            },
        );
        if let Some(output) = app.outputs.get(index) {
            app.text.draw_in(
                canvas,
                Rect::new(
                    tile.x,
                    label.bottom(),
                    tile.width,
                    app.text.line_height(theme::small_text_size()) + 2,
                ),
                Align::Centre,
                &layout::resolution(output),
                theme::small_text_size(),
                theme::role_text_muted(),
            );
        }
    }
}

fn picker(canvas: &mut Canvas, app: &App, target: Target, square: Rect, strip: Rect, patch: Rect) {
    let picker = *app.picker(target);
    colour_picker::paint(canvas, picker, square, strip, theme::role_button_edge());
    if !patch.is_empty() {
        // Show both picked and contrast-adjusted patches when the active theme adapts the accent
        // for visibility; show only the picked patch when the theme keeps its own colours.
        let chosen = picker.rgb();
        let effective = seeddesk_ui::appearance::Accent::from_rgb(chosen)
            .effective_rgb()
            .unwrap_or(chosen);
        let lifted = target == Target::Primary && effective != chosen;
        let left = if lifted {
            Rect::new(patch.x, patch.y, patch.width / 2, patch.height)
        } else {
            patch
        };
        let style = SwatchStyle::standard();
        swatch::swatch(canvas, left, opaque(chosen), swatch::Look::IDLE, &style);
        if lifted {
            let right = Rect::new(
                patch.x + patch.width / 2,
                patch.y,
                patch.width - patch.width / 2,
                patch.height,
            );
            swatch::swatch(canvas, right, opaque(effective), swatch::Look::IDLE, &style);
        }
    }
}

fn preview(canvas: &mut Canvas, app: &App, layout: &layout::Layout, size: f32) {
    let area = layout.preview;
    canvas.fill(area, theme::role_chrome());
    match app.page {
        Page::Background => {
            let display = app.selected_output().or_else(|| app.outputs.first());
            let ratio = display.map_or(16.0 / 9.0, |d| {
                f64::from(d.width) / f64::from(d.height.max(1))
            });
            let w = (f64::from(area.width - 16).min(f64::from(area.height - 40) * ratio)).max(1.0)
                as i32;
            let h = (f64::from(w) / ratio).max(1.0) as i32;
            let picture = Rect::new(area.x + (area.width - w) / 2, area.y + 8, w, h);
            match app.background() {
                Background::Solid { rgb } => canvas.fill(picture, opaque(*rgb)),
                background => {
                    if matches!(background, Background::BuiltIn) {
                        canvas.fill(
                            picture,
                            seeddesk_ui::appearance::theme::with(|t| {
                                t.palette.settings.preview_desktop.argb()
                            }),
                        );
                    }
                    let source = app.preview_source();
                    if let Some(image) = app
                        .preview_image
                        .as_ref()
                        .filter(|_| source.is_some() && source == app.preview_asset)
                    {
                        let target_size = display.map_or([1920, 1080], |d| {
                            [
                                ((u64::from(d.width) * u64::from(d.scale_percent) + 50) / 100)
                                    .max(1) as u32,
                                ((u64::from(d.height) * u64::from(d.scale_percent) + 50) / 100)
                                    .max(1) as u32,
                            ]
                        });
                        let scale = canvas.scale();
                        let high_contrast = seeddesk_ui::appearance::high_contrast();
                        if high_contrast {
                            for y in 0..h {
                                let pos_y = display.map_or(y as u32 * 1080 / h as u32, |d| {
                                    (y as u64 * u64::from(d.height) * u64::from(d.scale_percent)
                                        / (100 * h as u64))
                                        as u32
                                });
                                for x in 0..w {
                                    let pos_x = display.map_or(x as u32 * 1920 / w as u32, |d| {
                                        (x as u64 * u64::from(d.width) * u64::from(d.scale_percent)
                                            / (100 * w as u64))
                                            as u32
                                    });
                                    let rgb = match source {
                                        Some(Preview::Print(print)) => {
                                            print.sample(image, target_size, [pos_x, pos_y])
                                        }
                                        _ => image.sample(background, target_size, [pos_x, pos_y]),
                                    };
                                    canvas.fill(
                                        Rect::new(picture.x + x, picture.y + y, 1, 1),
                                        u32::from_be_bytes([255, rgb[0], rgb[1], rgb[2]]),
                                    );
                                }
                            }
                        } else {
                            let sample_x: Vec<u32> = (0..w)
                                .map(|x| {
                                    display.map_or(x as u32 * 1920 / w as u32, |d| {
                                        (x as u64 * u64::from(d.width) * u64::from(d.scale_percent)
                                            / (100 * w as u64))
                                            as u32
                                    })
                                })
                                .collect();
                            let dev_left = picture.x * scale;
                            let dev_right = (picture.x + w) * scale;
                            let mut row_bytes = Vec::new();
                            for y in 0..h {
                                let dev_y0 = (picture.y + y) * scale;
                                let dev_y1 = dev_y0 + scale;
                                let mut row_filled = false;
                                for dy in dev_y0..dev_y1 {
                                    let Some((first_col, dst_row)) =
                                        canvas.device_row(dy, dev_left, dev_right)
                                    else {
                                        continue;
                                    };
                                    if !row_filled {
                                        let pos_y =
                                            display.map_or(y as u32 * 1080 / h as u32, |d| {
                                                (y as u64
                                                    * u64::from(d.height)
                                                    * u64::from(d.scale_percent)
                                                    / (100 * h as u64))
                                                    as u32
                                            });
                                        row_bytes.resize(dst_row.len(), 0);
                                        let mut cached_x = i32::MIN;
                                        let mut cached_pixel = [0_u8; 4];
                                        for (index, dst) in
                                            row_bytes.as_chunks_mut::<4>().0.iter_mut().enumerate()
                                        {
                                            let lx = (first_col + index as i32 - dev_left) / scale;
                                            if lx != cached_x {
                                                cached_x = lx;
                                                let pos_x = sample_x[lx as usize];
                                                let rgb = match source {
                                                    Some(Preview::Print(print)) => print.sample(
                                                        image,
                                                        target_size,
                                                        [pos_x, pos_y],
                                                    ),
                                                    _ => image.sample(
                                                        background,
                                                        target_size,
                                                        [pos_x, pos_y],
                                                    ),
                                                };
                                                cached_pixel = u32::from_be_bytes([
                                                    255, rgb[0], rgb[1], rgb[2],
                                                ])
                                                .to_le_bytes();
                                            }
                                            dst.copy_from_slice(&cached_pixel);
                                        }
                                        row_filled = true;
                                    }
                                    dst_row.copy_from_slice(&row_bytes);
                                }
                            }
                        }
                    }
                }
            }
            if app.editing_lock() {
                if matches!(app.background(), Background::BuiltIn) {
                    canvas.fill(
                        picture,
                        seeddesk_ui::appearance::theme::with(|t| {
                            t.palette.settings.preview_locked.argb()
                        }),
                    );
                } else {
                    // As thick as the theme lays its scrim over a picture
                    // behind the lock screen.
                    let (scrim, opacity) = seeddesk_ui::appearance::theme::with(|t| {
                        (
                            t.palette.settings.preview_scrim.argb(),
                            t.palette.shell.lock_scrim.alpha(),
                        )
                    });
                    canvas.fill_blended(picture, scrim, f64::from(opacity) / 255.0);
                }
                app.text.draw_in(
                    canvas,
                    picture.inset_xy(8, 0),
                    Align::Centre,
                    t("Locked"),
                    size,
                    theme::role_text_strong(),
                );
            }
        }
        Page::Appearance => {
            let h = crate::pages::appearance::theme::row_height();
            let left = area.x + 10;
            let top = area.y + layout::PREVIEW_TOP_INSET;
            let width = area.width - 20;
            for (i, line) in [
                t("Ordinary interface text"),
                "A-long-filename-with-important-details — 2026.txt",
                t("Menu entry: Open containing folder…"),
            ]
            .iter()
            .enumerate()
            {
                let row = Rect::new(left, top + i as i32 * h, width, h);
                if i == 1 {
                    canvas.fill(row, theme::row_selected());
                }
                app.text.draw_in(
                    canvas,
                    row.inset_xy(6, 0),
                    Align::Left,
                    line,
                    size,
                    theme::role_text(),
                );
            }
            if !app.preview_menu {
                app.mono_text.draw_in(
                    canvas,
                    Rect::new(left + 6, top + h * 5, width - 12, h),
                    Align::Left,
                    t("Monospace: 0123456789 · source_code.txt"),
                    size,
                    theme::role_text(),
                );
            }
        }
    }
}

/// Paints the tab strip without button faces or outlines (tabs switch pages rather than triggering
/// actions); the active tab keeps its own ground with an underline in the previewed primary colour.
fn tab_strip(canvas: &mut Canvas, app: &App, layout: &layout::Layout) {
    if layout.tabs.slots.is_empty() {
        return;
    }
    seeddesk_app_widgets::tabs::paint(
        canvas,
        &app.text,
        &layout.tabs,
        &app.tab_strip(),
        &crate::pages::appearance::theme::tab_strip(),
        ButtonState::Idle,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::appearance::app::Kind;
    use crate::test_support::keep_rendered;
    use seeddesk_app_drawing::text::Text;
    use seeddesk_settings_ui::test_support::{rect_centre, Frame};
    use seeddesk_ui::appearance::service::Output;

    fn model() -> App {
        seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
        App::model(
            Text::new().unwrap(),
            Text::monospace().unwrap(),
            seeddesk_ui::appearance::Snapshot::default(),
            None,
        )
    }

    fn drawn(app: &mut App, width: i32, height: i32) -> Frame {
        app.width = width;
        app.height = height;
        keep_rendered(width, height, 1, |canvas| frame(canvas, app))
    }

    #[track_caller]
    fn control_area(app: &App, action: Action) -> Rect {
        layout::compute(app)
            .controls
            .iter()
            .find(|control| control.action == action)
            .unwrap_or_else(|| panic!("{action:?} is visible"))
            .area
    }

    fn output(name: &str, x: i32, selected: bool) -> Output {
        Output {
            name: name.into(),
            x,
            y: 0,
            width: 1920,
            height: 1080,
            pixel_width: 1920,
            pixel_height: 1080,
            scale_percent: 100,
            selected,
        }
    }

    #[test]
    fn the_pages_are_a_strip_of_tabs_and_the_showing_one_is_marked() {
        let (width, height) = (900, 700);
        let mut app = model();
        app.page = Page::Background;
        app.hovered = Some(Action::Page(Page::Appearance));
        let frame = drawn(&mut app, width, height);
        let style = crate::pages::appearance::theme::tab_strip();
        let strip = layout::compute(&app).tabs.area.height;
        let centres = [width / 4, width * 3 / 4];
        let ground = |x: i32| frame.pixel(x, strip / 4);
        let (showing, hovered) = (ground(centres[0]), ground(centres[1]));
        assert_eq!(showing, seeddesk_app_widgets::tabs::chosen_face());
        assert_eq!(hovered, seeddesk_ui::hover_tint_argb(style.ground));
        assert_ne!(showing, hovered);
        assert!(
            !frame.holds(Rect::new(0, 0, width, strip), theme::role_button_edge()),
            "a tab was drawn with a button's outline"
        );
        let mark = style.accent.thickness;
        assert_eq!(
            frame.pixel(centres[0], strip - mark / 2 - 1),
            seeddesk_app_widgets::tabs::accent(),
            "the showing tab carries its mark"
        );
        let layout = layout::compute(&app);
        let mut covered = 0;
        for control in &layout.controls {
            if let Action::Page(page) = control.action {
                let (x, y) = rect_centre(control.area);
                assert_eq!(layout.hit(x, y), Some(Action::Page(page)));
                assert_eq!(control.area.y, layout.tabs.area.y);
                assert_eq!(control.area.height, layout.tabs.area.height);
                covered += control.area.width;
            }
        }
        assert_eq!(covered, layout.tabs.area.width, "the tabs tile the strip");
    }

    #[test]
    fn the_chosen_screen_is_the_one_drawn_as_chosen() {
        let (width, height) = (900, 1200);
        let mut app = model();
        app.outputs = vec![
            output("card1-DP-1", 0, true),
            output("card1-DP-2", 1920, false),
        ];
        let frame = drawn(&mut app, width, height);
        let tiles = layout::compute(&app).screens.tiles;
        assert_eq!(tiles.len(), 2);
        let inside = |frame: &Frame, tile: &Rect| frame.pixel(tile.x + tile.width / 2, tile.y + 4);
        assert_ne!(
            inside(&frame, &tiles[0]),
            inside(&frame, &tiles[1]),
            "the chosen screen does not look like the others"
        );
        app.screen = 1;
        let frame = drawn(&mut app, width, height);
        assert_ne!(inside(&frame, &tiles[1]), inside(&frame, &tiles[0]));
    }

    /// Guards that AllScreens renders as a checkbox rather than a full-row button (which would read
    /// like a mutually exclusive choice).
    #[test]
    fn using_one_background_everywhere_is_drawn_as_a_box_ticked_or_not() {
        let (width, height) = (900, 1200);
        let mut app = model();
        let frame = drawn(&mut app, width, height);
        let row = control_area(&app, Action::AllScreens);
        let words = check_box_area(row);
        let side = words.height.min(theme::text_size() as i32 + 6).max(8);
        let inside_box = (words.x + 2, words.centre_y());
        let middle = (words.x + side / 2, words.centre_y());
        let past_words = (row.right() - 4, row.centre_y());
        assert_eq!(
            frame.pixel(past_words.0, past_words.1),
            crate::theme::role_background(),
            "the row around the words is not a button"
        );
        assert_eq!(
            frame.pixel(row.x, row.centre_y()),
            crate::theme::role_background(),
            "nor is it edged while it does not have the keyboard"
        );
        assert_eq!(
            frame.pixel(inside_box.0, inside_box.1),
            theme::role_field(),
            "an unticked box is empty"
        );
        assert_eq!(frame.pixel(middle.0, middle.1), theme::role_field());

        app.activate(Action::AllScreens);
        let frame = drawn(&mut app, width, height);
        assert_eq!(
            frame.pixel(inside_box.0, inside_box.1),
            theme::button_primary(),
            "a ticked box is filled"
        );
        assert!(
            frame.holds(
                Rect::new(words.x, words.y, side, words.height),
                theme::role_text_strong(),
            ),
            "and marked with a tick"
        );
        assert_eq!(
            frame.pixel(past_words.0, past_words.1),
            crate::theme::role_background()
        );

        app.focus = Some(Action::AllScreens);
        let frame = drawn(&mut app, width, height);
        assert_eq!(
            frame.pixel(row.x, row.centre_y()),
            theme::field_edge_focused(),
            "the row with the keyboard is edged"
        );
        assert_eq!(
            frame.pixel(inside_box.0, inside_box.1),
            theme::button_primary(),
            "and the edge leaves the box alone"
        );
    }

    #[test]
    fn a_row_of_answers_lights_its_chosen_one_and_says_when_it_has_the_keys() {
        let (width, height) = (900, 1200);
        let mut app = model();
        let style = SegmentedStyle::standard();
        // Just inside an answer, past the row's edge and the line before it
        // and clear of its centred words: the face's own colour.
        let face = |frame: &Frame, area: Rect| frame.pixel(area.x + 5, area.centre_y());
        let frame = drawn(&mut app, width, height);
        let (original, picture) = (
            control_area(&app, Action::Kind(Kind::Original)),
            control_area(&app, Action::Kind(Kind::Picture)),
        );
        assert_eq!(original.right(), picture.x, "the answers meet in one row");
        assert_eq!(face(&frame, original), style.chosen.face(ButtonState::Idle));
        assert_eq!(face(&frame, picture), style.plain.face(ButtonState::Idle));
        assert_eq!(frame.pixel(picture.x, picture.centre_y()), style.divider);
        assert_eq!(
            frame.pixel(picture.centre_x(), picture.y),
            style.edge,
            "a row without the keys is edged as every button is"
        );

        app.focus = Some(Action::Kind(Kind::Original));
        app.activate(Action::Kind(Kind::Picture));
        let frame = drawn(&mut app, width, height);
        let (original, picture) = (
            control_area(&app, Action::Kind(Kind::Original)),
            control_area(&app, Action::Kind(Kind::Picture)),
        );
        assert_eq!(face(&frame, picture), style.chosen.face(ButtonState::Idle));
        assert_eq!(face(&frame, original), style.plain.face(ButtonState::Idle));
        assert_eq!(
            frame.pixel(picture.centre_x(), picture.y),
            theme::field_edge_focused(),
            "the row with the keys wears the focus colour"
        );
    }

    #[test]
    fn the_text_size_is_drawn_as_a_number_with_its_unit() {
        let (width, height) = (900, 1200);
        let mut app = model();
        app.page = Page::Appearance;
        let style = NumberStyle::standard();
        let frame = drawn(&mut app, width, height);
        let number = app.text_size_layout(control_area(&app, Action::TextSize));
        assert!(frame.holds(number.content, style.field.ink), "the number");
        // The unit is one small glyph whose soft edges need not reach its ink
        // exactly: a pixel nearer the unit's colour than the field's face is
        // the unit drawn.
        let near = |colour: u32, to: u32| {
            (0..3)
                .map(|shift| {
                    let part = |c: u32| i64::from((c >> (shift * 8)) & 0xff);
                    (part(colour) - part(to)).pow(2)
                })
                .sum::<i64>()
        };
        let unit = number.unit;
        assert!(
            (unit.y..unit.bottom()).any(|y| (unit.x..unit.right()).any(|x| {
                let colour = frame.pixel(x, y);
                near(colour, style.unit) < near(colour, style.field.face)
            })),
            "its unit"
        );
        assert!(
            number.unit.right() <= number.up.x,
            "the arrows stand after it"
        );
        assert_eq!(
            frame.pixel(number.content.centre_x(), number.frame.y),
            style.field.edge
        );
        app.focus = Some(Action::TextSize);
        let frame = drawn(&mut app, width, height);
        assert_eq!(
            frame.pixel(number.content.centre_x(), number.frame.y),
            style.field.focused_edge
        );
    }

    #[test]
    fn the_square_gives_back_the_color_it_draws_under_the_pointer() {
        let (width, height) = (900, 1200);
        let mut app = model();
        app.page = Page::Appearance;
        drawn(&mut app, width, height);
        let square = control_area(&app, Action::ColorSquare(Target::Primary));
        for (across, down) in [(0.25, 0.25), (0.5, 0.5), (0.9, 0.1)] {
            let x = square.x + (f64::from(square.width) * across) as i32;
            let y = square.y + (f64::from(square.height) * down) as i32;
            app.press(f64::from(x), f64::from(y));
            app.release(f64::from(x), f64::from(y));
            let chosen = app
                .draft
                .accent
                .chosen_rgb()
                .expect("pointing at the square chooses a colour");
            let frame = drawn(&mut app, width, height);
            let mut nearest = u32::MAX;
            for offset_y in -1..=1 {
                for offset_x in -1..=1 {
                    let drawn = frame.pixel(x + offset_x, y + offset_y);
                    let distance = [16, 8, 0]
                        .iter()
                        .enumerate()
                        .map(|(index, shift)| {
                            let drawn = (drawn >> shift) & 255;
                            let wanted = u32::from(chosen[index]);
                            drawn.abs_diff(wanted)
                        })
                        .sum::<u32>();
                    nearest = nearest.min(distance);
                }
            }
            // Within the step the gradient is drawn at, which is the most a
            // continuous thing shown on a grid of pixels can promise.
            assert!(
                nearest <= 12,
                "the colour drawn at ({across}, {down}) is {nearest} away from the one chosen"
            );
        }
    }

    #[test]
    fn a_settled_window_says_nothing_and_an_unapplied_one_says_what_is_left() {
        let mut app = model();
        let bar = layout::compute(&app).status.area;
        let frame = drawn(&mut app, 900, 700);
        assert!(
            !frame.anything_in(bar, crate::theme::role_background()),
            "a settled window has nothing to report"
        );
        app.activate(Action::Kind(Kind::Solid));
        let frame = drawn(&mut app, 900, 700);
        assert!(
            frame.anything_in(bar, crate::theme::role_background()),
            "an unapplied choice says so"
        );
    }
}
