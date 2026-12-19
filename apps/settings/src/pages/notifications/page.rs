//! Draws each app's thumbnail and the Do Not Disturb bell in a dedicated left margin column so form
//! rows preserve their standard alignment.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::icon;
use seeddesk_app_drawing::text::Text;
use seeddesk_control_ui::form::App;
use seeddesk_control_ui::{theme, RowKind};
use seeddesk_ui::appearance::icon_set::shell::{ProgramMark, StatusMark};
use seeddesk_ui::appearance::icon_set::Icon;

use super::view::{Notifications, Pictures, APP, DND, DND_OFF};
use crate::form::FormPage;

/// How large a picture is drawn: the size of the desktop's thumbnails.
const PICTURE: i32 = 16;
const GAP: i32 = 6;

pub(in crate::pages) fn open(text: Text, title: &str, wake: Box<dyn Fn() + Send>) -> FormPage {
    let pictures = Pictures::default();
    let painted = pictures.clone();
    FormPage::new(text, title, Box::new(Notifications::new(pictures)), wake).with_overlay(Box::new(
        move |canvas: &mut Canvas<'_>, app: &App| hang(canvas, app, &painted),
    ))
}

/// Draw a picture beside every heading the form shows: the app's own, the
/// mark of a program without a picture when the desktop sent none or only a
/// theme name, and the bell, struck through while Do Not Disturb is on.
pub(super) fn hang(canvas: &mut Canvas<'_>, app: &App, pictures: &Pictures) {
    let top = app.style.content_top();
    let bottom = app.content_bottom();
    if bottom <= top {
        return;
    }
    let quiet = app
        .view
        .rows
        .iter()
        .any(|row| row.action_id.as_deref() == Some(DND_OFF));
    let lead = theme::heading_row_extra() / 2 + (theme::line_height() - PICTURE) / 2;
    let padding = theme::row_padding();
    canvas.clipped(Rect::new(0, top, app.width, bottom - top), |canvas| {
        for (index, rect) in app.layout() {
            let row = &app.view.rows[index];
            let x = rect.x + padding - GAP - PICTURE;
            if row.kind != RowKind::Heading || x < 0 {
                continue;
            }
            let area = Rect::new(x, rect.y + lead, PICTURE, PICTURE);
            if row.id == DND {
                let bell = if quiet {
                    StatusMark::BellSilenced
                } else {
                    StatusMark::Bell
                };
                icon::draw_member(
                    canvas,
                    area,
                    Icon::Status(bell),
                    crate::theme::role_text_strong(),
                );
            } else if let Some(key) = row.id.strip_prefix(APP) {
                match pictures.of(key) {
                    Some(picture) => canvas.picture(area, &picture),
                    None => icon::draw_member(
                        canvas,
                        area,
                        Icon::Program(ProgramMark::Plain),
                        crate::theme::role_text_muted(),
                    ),
                }
            }
        }
    });
}
