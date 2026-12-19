use crate::app::App;
use crate::messages::Notice;
use seeddesk_app_documents::printing::Document;
use seeddesk_app_media::picture::{memory, Picture};

/// The picture as it is printed, a floating selection laid where it floats,
/// or what kept it from being prepared: the memory for the copy the printed
/// document holds, said before any of it is allocated.
pub fn document(app: &App) -> Result<Document, Notice> {
    let failed = |trouble: Notice| {
        crate::messages::context(
            "The picture could not be printed: {trouble}",
            &[],
            "trouble",
            trouble,
            "The picture could not be printed.",
        )
    };
    let mut image = app.image.clone();
    if let Some(floating) = &app.floating {
        image
            .stamp(&floating.image, floating.x, floating.y)
            .map_err(failed)?;
    }
    let size = u32::try_from(image.width())
        .ok()
        .zip(u32::try_from(image.height()).ok());
    let pixels = memory::copy(image.argb(), size)
        .map_err(|shortfall| failed(crate::image::needs_memory(&shortfall)))?;
    let picture = Picture::new(image.width(), image.height(), pixels).ok_or_else(|| {
        failed(crate::messages::notice(
            "The picture operation stopped before it finished.",
            &[],
        ))
    })?;
    Ok(Document::picture(
        crate::messages::text("Paint picture"),
        picture,
    ))
}
#[cfg(test)]
mod tests {
    #[test]
    fn printing_includes_floating_pixels_without_committing_them() {
        let mut app = crate::app::App::start().unwrap();
        app.image = crate::image::Image::new(2, 1, 0xffff0000).unwrap();
        app.floating = Some(crate::test_support::plain_floating(
            crate::image::Image::new(1, 1, 0xff0000ff).unwrap(),
            1,
            0,
        ));
        let doc = super::document(&app).unwrap();
        let seeddesk_app_documents::printing::Content::Picture(image) = &doc.content[0] else {
            panic!()
        };
        assert_eq!(image.pixels(), &[0xffff0000, 0xff0000ff]);
        assert!(app.floating.is_some());
        assert_eq!(app.image.row(0).unwrap(), &[0xffff0000, 0xffff0000]);
    }
}
