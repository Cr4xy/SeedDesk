//! Paints window chrome (sidebar, search, heading); pages render into their own box-sized canvas
//! and [`blit`] composites those pixels into the window buffer.

use crate::localization::text as t;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_media::picture::Picture;
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::scrollbar::Look;
use seeddesk_app_widgets::split_pane::SplitStyle;
use seeddesk_ui::appearance::{metric, skin, text_pixels};
use std::sync::Arc;

use super::layout::{self, Line, Target};
use super::search::Hit;
use super::{Focus, Shell};
use crate::page::{entry, PageId, CATALOG};
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const DRAW: WidgetSource = widget_source!(Draw);

pub fn search_text_size() -> f32 {
    text_pixels(13.0)
}

pub fn search_field() -> seeddesk_app_widgets::controls::FieldStyle {
    theme::field(search_text_size())
}

/// Every page's sidebar icon, decoded once.
pub struct Icons(Vec<Arc<Picture>>);

impl Icons {
    pub fn new() -> Self {
        Self(
            CATALOG
                .iter()
                .map(|page| {
                    let pixels = page
                        .icon
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|pixel| u32::from_le_bytes(*pixel))
                        .collect();
                    Arc::new(Picture::new(64, 64, pixels).expect("A complete Settings page icon"))
                })
                .collect(),
        )
    }

    pub fn of(&self, page: PageId) -> Option<&Arc<Picture>> {
        self.0.get(page.index())
    }
}

/// Draw everything but the page's own pixels and the divider beside the
/// sidebar ([`divider`]).
pub fn frame(canvas: &mut Canvas, shell: &Shell) {
    canvas.clear(theme::role_background());
    sidebar(canvas, shell, &shell.icons);
    heading(canvas, shell, &shell.icons);
}

/// Must be drawn after page blit because the hover/focus band overlaps both edges.
pub fn divider(canvas: &mut Canvas, shell: &Shell) {
    layout::split(shell).paint(canvas, shell.sidebar_split.look(), &SplitStyle::standard());
}

fn sidebar(canvas: &mut Canvas, shell: &Shell, icons: &Icons) {
    let bar = layout::sidebar(shell);
    canvas.fill(bar, theme::role_sidebar());
    shell.text.draw_in(
        canvas,
        layout::title(shell),
        Align::Left,
        t("Settings"),
        text_pixels(20.0),
        theme::text(),
    );
    search(canvas, shell);
    let list = layout::list(shell);
    if !shell.searching() {
        let layout = layout::tree_layout(shell);
        let hovered = shell.hovered.and_then(|t| match t {
            Target::Page(p) => Some(super::Navigation::Page(p)),
            Target::Group(g) => Some(super::Navigation::Group(g)),
            _ => None,
        });
        let style = seeddesk_app_widgets::tree::Style {
            background: theme::role_sidebar(),
            ..Default::default()
        };
        shell.tree.paint(
            canvas,
            &shell.text,
            &layout,
            &style,
            hovered.as_ref(),
            shell.keyboard && shell.focus == Focus::Search,
        );
    } else {
        canvas.clipped(list, |canvas| {
            for placed in layout::placed(shell) {
                if placed.area.bottom() < list.y || placed.area.y > list.bottom() {
                    continue;
                }
                line(canvas, shell, icons, &placed.line, placed.area);
            }
        });
    }
    layout::scrollbar(shell).inset(metric(1)).paint(
        canvas,
        Look {
            track: None,
            thumb: theme::role_surface_edge(),
            radius: metric(3),
        },
    );
}

fn search(canvas: &mut Canvas, shell: &Shell) {
    let focused = shell.focus == Focus::Search && shell.keyboard;
    let clear = shell
        .hovered
        .filter(|target| *target == Target::ClearSearch)
        .map(|_| {
            seeddesk_ui::ButtonState::from_pointer(
                true,
                true,
                shell.pressed == Some(Target::ClearSearch),
            )
        })
        .unwrap_or(seeddesk_ui::ButtonState::Idle);
    find_bar::paint_box(
        canvas,
        &shell.text,
        &layout::search_parts(shell),
        &shell.search,
        focused,
        t("Find a setting"),
        &search_field(),
        clear,
    );
}

fn line(canvas: &mut Canvas, shell: &Shell, icons: &Icons, line: &Line, area: Rect) {
    match line {
        Line::Heading(group) => {
            shell.text.draw_in(
                canvas,
                Rect::new(
                    area.x + metric(8),
                    area.y + metric(8),
                    area.width,
                    area.height - metric(8),
                ),
                Align::Left,
                &group.label().to_uppercase(),
                text_pixels(11.0),
                theme::muted(),
            );
        }
        Line::Page(page) => {
            let target = Target::Page(*page);
            page_row(
                canvas,
                shell,
                icons,
                *page,
                area,
                *page == shell.selected,
                target,
            );
        }
        Line::Hit(index, hit @ Hit::Page(page)) => {
            let highlighted = shell.highlighted == Some(*index);
            page_row(
                canvas,
                shell,
                icons,
                *page,
                area,
                highlighted,
                Target::Hit(*hit),
            );
        }
        Line::Hit(index, hit @ Hit::Setting(_, setting)) => {
            let _control = seeddesk_app_drawing::shown_text::control();
            let target = Target::Hit(*hit);
            let highlighted = shell.highlighted == Some(*index);
            row_face(canvas, shell, area, highlighted, target);
            shell.text.draw_in(
                canvas,
                Rect::new(
                    area.x + metric(10),
                    area.y,
                    area.width - metric(14),
                    area.height,
                ),
                Align::Left,
                t(setting),
                text_pixels(12.5),
                if highlighted {
                    theme::text()
                } else {
                    theme::muted()
                },
            );
        }
        Line::Nothing => {
            let shown = shell.text.ellipsize(
                shell.displayed_query.trim(),
                text_pixels(12.5),
                area.width - metric(20),
            );
            shell.text.draw_in(
                canvas,
                Rect::new(
                    area.x + metric(8),
                    area.y + metric(6),
                    area.width - metric(16),
                    metric(22),
                ),
                Align::Left,
                t("No setting matches"),
                text_pixels(13.0),
                theme::text(),
            );
            shell.text.draw_in(
                canvas,
                Rect::new(
                    area.x + metric(8),
                    area.y + metric(28),
                    area.width - metric(16),
                    metric(22),
                ),
                Align::Left,
                &crate::localization::message("quoted-query", &[("query", &shown)]),
                text_pixels(12.5),
                theme::muted(),
            );
        }
    }
}

fn row_face(canvas: &mut Canvas, shell: &Shell, area: Rect, chosen: bool, target: Target) {
    let hovered = shell.hovered == Some(target);
    let pressed = shell.pressed == Some(target);
    let face = if chosen {
        theme::selection()
    } else if hovered {
        let state = seeddesk_ui::ButtonState::from_pointer(true, true, pressed);
        seeddesk_app_ui::ButtonPalette::new(
            theme::role_sidebar(),
            theme::pressed(),
            theme::role_sidebar(),
        )
        .face(state)
    } else {
        return;
    };
    let radius = seeddesk_ui::appearance::theme::with(|t| t.shape.settings.shell_row_radius);
    let plate = looks::widget()
        .rest(looks::colour(face))
        .corners(looks::rounded(metric(radius)));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(area),
            &plate,
            skin::State::REST
                .selected(chosen)
                .hovered(hovered)
                .pressed(hovered && pressed),
        );
    });
}

fn page_row(
    canvas: &mut Canvas,
    shell: &Shell,
    icons: &Icons,
    page: PageId,
    area: Rect,
    chosen: bool,
    target: Target,
) {
    let _control = seeddesk_app_drawing::shown_text::control();
    row_face(canvas, shell, area, chosen, target);
    if chosen {
        canvas.fill_rounded(
            Rect::new(
                area.x,
                area.y + metric(9),
                metric(3),
                area.height - metric(18),
            ),
            seeddesk_ui::appearance::theme::with(|t| t.shape.settings.chosen_stripe_radius),
            theme::accent(),
        );
    }
    let icon = metric(24);
    if let Some(picture) = icons.of(page) {
        seeddesk_app_drawing::icon::draw_artwork(
            canvas,
            Rect::new(
                area.x + metric(12),
                area.y + (area.height - icon) / 2,
                icon,
                icon,
            ),
            picture,
            page.mark(),
            if chosen {
                theme::role_text_strong()
            } else {
                theme::text()
            },
        );
    }
    let label_x = area.x + metric(12) + icon + metric(12);
    shell.text.draw_in(
        canvas,
        Rect::new(
            label_x,
            area.y,
            area.right() - label_x - metric(6),
            area.height,
        ),
        Align::Left,
        entry(page).display_title(),
        text_pixels(13.5),
        if chosen {
            theme::role_text_strong()
        } else {
            theme::text()
        },
    );
}

fn heading(canvas: &mut Canvas, shell: &Shell, icons: &Icons) {
    let area = layout::heading(shell);
    if area.is_empty() {
        return;
    }
    canvas.fill(area, theme::role_background());
    canvas.fill(
        Rect::new(area.x, area.bottom(), area.width, 1),
        theme::role_divider(),
    );
    let icon = metric(34);
    if let Some(picture) = icons.of(shell.selected) {
        seeddesk_app_drawing::icon::draw_artwork(
            canvas,
            Rect::new(
                area.x + metric(20),
                area.y + (area.height - icon) / 2,
                icon,
                icon,
            ),
            picture,
            shell.selected.mark(),
            theme::role_text_strong(),
        );
    }
    let (title, summary) = shell.heading();
    let left = area.x + metric(20) + icon + metric(14);
    let width = area.right() - left - metric(20);
    shell.text.draw_in(
        canvas,
        Rect::new(left, area.y + metric(10), width, metric(26)),
        Align::Left,
        title,
        text_pixels(19.0),
        theme::role_text_strong(),
    );
    shell.text.draw_in(
        canvas,
        Rect::new(left, area.y + metric(36), width, metric(20)),
        Align::Left,
        summary,
        text_pixels(12.5),
        theme::muted(),
    );
}

/// Blit ARGB8888 page buffer into window buffer (units in buffer pixels; clips out-of-bounds rows).
pub fn blit(
    window: &mut [u8],
    window_width: i32,
    page: &[u8],
    page_width: i32,
    page_height: i32,
    origin: (i32, i32),
) {
    let (left, top) = origin;
    if left < 0 || top < 0 || page_width <= 0 || page_height <= 0 || left >= window_width {
        return;
    }
    let columns = page_width.min(window_width - left) as usize;
    let window_stride = window_width as usize * 4;
    let page_stride = page_width as usize * 4;
    for row in 0..page_height as usize {
        let to = (top as usize + row) * window_stride + left as usize * 4;
        let from = row * page_stride;
        let (Some(target), Some(source)) = (
            window.get_mut(to..to + columns * 4),
            page.get(from..from + columns * 4),
        ) else {
            break;
        };
        target.copy_from_slice(source);
    }
}

#[cfg(test)]
mod tests {
    use super::blit;

    #[test]
    fn a_page_is_laid_into_its_box_and_nowhere_else() {
        let mut window = vec![0_u8; 4 * 4 * 4];
        let page = vec![0xff_u8; 2 * 2 * 4];
        blit(&mut window, 4, &page, 2, 2, (1, 1));
        for y in 0..4 {
            for x in 0..4 {
                let inside = (1..3).contains(&x) && (1..3).contains(&y);
                let at = (y * 4 + x) * 4;
                assert_eq!(window[at] == 0xff, inside, "{x},{y}");
            }
        }
    }

    #[test]
    fn a_page_wider_than_the_window_is_cut_at_its_edge() {
        let mut window = vec![0_u8; 3 * 2 * 4];
        let page = vec![0xff_u8; 4 * 4 * 4];
        blit(&mut window, 3, &page, 4, 4, (1, 0));
        assert_eq!(window[0], 0);
        assert_eq!(window[4], 0xff);
        assert_eq!(window[(3 * 2 - 1) * 4], 0xff);
    }
}
