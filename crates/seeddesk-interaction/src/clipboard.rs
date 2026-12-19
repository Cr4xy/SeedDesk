//! Clipboard formats for fields which explicitly accept extracted text.

/// Custom opt-in MIME type for text extracted from an image; advertising it as ordinary text would
/// make image-capable apps paste the text instead of the image, since MIME requests do not reveal
/// image support.
pub const PICTURE_TEXT_MIME_TYPE: &str = "application/x-seeddesk-picture-text";

/// Formats accepted by a text-only field, in preference order. Copying text
/// must still offer only ordinary text formats, never the derived format.
pub const TEXT_PASTE_MIME_TYPES: [&str; 4] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    PICTURE_TEXT_MIME_TYPE,
];

/// Choose text for a text-only destination, preferring the source's own text
/// over a reading of its picture. Image-capable destinations choose their own
/// formats and need not opt in to picture reading at all.
pub fn preferred_text_mime(offered: &[String]) -> Option<&'static str> {
    TEXT_PASTE_MIME_TYPES
        .into_iter()
        .find(|wanted| offered.iter().any(|mime| mime == wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_fields_opt_in_to_picture_reading_without_displacing_copied_text() {
        let picture = vec!["image/png".to_owned(), PICTURE_TEXT_MIME_TYPE.to_owned()];
        assert_eq!(preferred_text_mime(&picture), Some(PICTURE_TEXT_MIME_TYPE));
        for natural in &TEXT_PASTE_MIME_TYPES[..3] {
            let mut mixed = picture.clone();
            mixed.push((*natural).to_owned());
            assert_eq!(preferred_text_mime(&mixed), Some(*natural));
        }
        assert_eq!(preferred_text_mime(&["image/png".to_owned()]), None);
        assert_eq!(preferred_text_mime(&[]), None);
    }
}
