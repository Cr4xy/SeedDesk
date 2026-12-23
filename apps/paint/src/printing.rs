use crate::app::App;
use crate::image::Image;
use crate::messages::{self, Notice};
use seeddesk_app_documents::document::UNTITLED;
use seeddesk_app_documents::printing::Document;
use seeddesk_app_media::picture::{memory, Picture};

/// The picture as it is seen, a floating piece laid where it floats, without
/// putting anything down in the one being worked on.
pub fn shown_picture(app: &App) -> Result<Image, Notice> {
    let mut image = app.image.clone();
    if let Some(floating) = &app.floating {
        image.stamp(&floating.image, floating.x, floating.y)?;
    }
    Ok(image)
}

/// What the printed pages and the printer's queue call the picture.
fn title(app: &App) -> String {
    let name = app.document.name();
    let untitled = app.document.path().is_none()
        && (name == UNTITLED || name == seeddesk_app_documents::localization::text(UNTITLED));
    if name.trim().is_empty() || untitled {
        messages::text("Paint picture").to_owned()
    } else {
        name
    }
}

/// The picture as it is printed,
/// or what kept it from being prepared: the memory for the copy the printed
/// document holds, said before any of it is allocated.
pub fn document(app: &App) -> Result<Document, Notice> {
    let failed = |trouble: Notice| {
        messages::context(
            "The picture could not be printed: {trouble}",
            &[],
            "trouble",
            trouble,
            "The picture could not be printed.",
        )
    };
    let image = shown_picture(app).map_err(failed)?;
    let size = u32::try_from(image.width())
        .ok()
        .zip(u32::try_from(image.height()).ok());
    let pixels = memory::copy(image.argb(), size)
        .map_err(|shortfall| failed(crate::image::needs_memory(&shortfall)))?;
    let picture = Picture::new(image.width(), image.height(), pixels).ok_or_else(|| {
        failed(messages::notice(
            "The picture operation stopped before it finished.",
            &[],
        ))
    })?;
    Ok(Document::picture(title(app), picture))
}
#[cfg(test)]
mod tests {
    use crate::app::{App, Command};
    use crate::image::Image;
    use crate::test_support::{hold_work, plain_floating, started_app, BLUE, RED};
    use seeddesk_app_documents::printing::Content;

    #[test]
    fn printing_includes_floating_pixels_without_committing_them() {
        let mut app = App::start().unwrap();
        app.image = Image::new(2, 1, RED).unwrap();
        app.floating = Some(plain_floating(Image::new(1, 1, BLUE).unwrap(), 1, 0));
        let doc = super::document(&app).unwrap();
        let Content::Picture(image) = &doc.content[0] else {
            panic!()
        };
        assert_eq!(image.pixels(), &[RED, BLUE]);
        assert!(app.floating.is_some());
        assert_eq!(app.image.row(0).unwrap(), &[RED, RED]);
    }

    #[test]
    fn a_printed_picture_goes_by_its_own_name_and_an_untitled_one_by_paints() {
        let mut app = App::start().unwrap();
        assert_eq!(super::document(&app).unwrap().title, "Paint picture");
        app.document.opened("/pictures/holiday.png".as_ref());
        assert_eq!(super::document(&app).unwrap().title, "holiday.png");
        app.document.opened("/pictures/Untitled".as_ref());
        assert_eq!(super::document(&app).unwrap().title, "Untitled");
    }

    #[test]
    fn print_waits_for_the_resize_under_way_and_opens_across_the_page() {
        let mut app = started_app();
        let held = hold_work(app.image_work_for_test());
        app.run(Command::RotateClockwise);
        app.run(Command::Print);
        assert!(
            !app.print.active(),
            "the turned picture is still being made"
        );
        let (job, reply) = held.borrow_mut().remove(0);
        let turned = crate::app::work_image(job);
        reply.send(turned).unwrap();
        app.tick(0);
        assert!(app.print.active());
        assert_eq!((app.image.width(), app.image.height()), (600, 800));
        assert!(!app.print.settings.page.landscape, "it is tall now");
        app.print.dismiss();
        let _ = held;
        app.run(Command::RotateClockwise);
        app.run(Command::Print);
        let (job, reply) = held.borrow_mut().remove(0);
        reply.send(crate::app::work_image(job)).unwrap();
        app.tick(0);
        assert!(app.print.active());
        assert!(app.print.settings.page.landscape, "and wide again");
    }
}
