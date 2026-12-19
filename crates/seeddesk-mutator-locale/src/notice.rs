//! One notice band value, with explicit ownership of the message it displays.
//! Raw host text is never a catalog key and overwriting a notice cannot retain
//! an earlier message descriptor by matching the displayed strings.
use seeddesk_locale::{messages::OwnedMessage, presentation, Language};
use std::{fmt, ops::Deref};

#[derive(Clone)]
pub struct Notice {
    rendered: String,
    source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailSeparator {
    Colon,
    Paragraph,
}

#[derive(Clone, PartialEq, Eq)]
enum Source {
    Raw,
    Owned {
        message: OwnedMessage,
        opaque_detail: Option<String>,
        detail_separator: DetailSeparator,
    },
}

impl Notice {
    /// Construct an owned notice with bounded arguments, placing unbounded names, paths, and
    /// diagnostics in detail; checked builds reject invalid templates while production falls back
    /// to the English catalog.
    pub fn navigation(
        key: &'static str,
        arguments: &[(&str, &str)],
        detail: Option<String>,
    ) -> Self {
        Self::resolve_navigation(
            OwnedMessage::new(&crate::navigation::CATALOG, key, arguments, None),
            detail,
            DetailSeparator::Colon,
        )
    }

    pub fn navigation_text(key: &'static str) -> Self {
        Self::navigation(key, &[], None)
    }

    pub fn navigation_detail(key: &'static str, detail: impl Into<String>) -> Self {
        Self::navigation(key, &[], Some(detail.into()))
    }

    pub fn navigation_block(
        key: &'static str,
        arguments: &[(&str, &str)],
        detail: Option<String>,
    ) -> Self {
        Self::resolve_navigation(
            OwnedMessage::new(&crate::navigation::CATALOG, key, arguments, None),
            detail,
            DetailSeparator::Paragraph,
        )
    }

    pub fn navigation_plural(
        key: &'static str,
        count: u64,
        arguments: &[(&str, &str)],
        detail: Option<String>,
    ) -> Self {
        Self::resolve_navigation(
            OwnedMessage::new(&crate::navigation::CATALOG, key, arguments, Some(count)),
            detail,
            DetailSeparator::Colon,
        )
    }

    fn resolve_navigation(
        message: OwnedMessage,
        opaque_detail: Option<String>,
        detail_separator: DetailSeparator,
    ) -> Self {
        let rendered = render(
            &message,
            opaque_detail.as_deref(),
            detail_separator,
            presentation::preferences().language,
        );
        debug_assert!(
            rendered.is_ok(),
            "{}",
            rendered
                .as_ref()
                .err()
                .map(String::as_str)
                .unwrap_or_default()
        );
        match rendered {
            Ok(rendered) => Self {
                rendered,
                source: Source::Owned {
                    message,
                    opaque_detail,
                    detail_separator,
                },
            },
            Err(_) => Self::raw(fallback_render(
                &message,
                opaque_detail.as_deref(),
                detail_separator,
            )),
        }
    }

    pub fn is_navigation(&self, key: &'static str) -> bool {
        self.is_owned_message(&OwnedMessage::new(
            &crate::navigation::CATALOG,
            key,
            &[],
            None,
        ))
    }

    /// Compare explicit message identity, independently of its opaque detail.
    /// Raw text never acquires ownership by matching the rendered sentence.
    pub fn is_owned_message(&self, expected: &OwnedMessage) -> bool {
        matches!(&self.source, Source::Owned { message, .. } if message == expected)
    }

    /// Retained byte estimate; callers account for the Notice header separately.
    /// Includes the descriptor's own accounting and saturates on overflow.
    pub fn retained_bytes(&self) -> usize {
        self.rendered.capacity().saturating_add(match &self.source {
            Source::Raw => 0,
            Source::Owned {
                message,
                opaque_detail,
                ..
            } => message
                .retained_bytes()
                .saturating_add(opaque_detail.as_ref().map_or(0, String::capacity)),
        })
    }

    pub fn raw(text: String) -> Self {
        Self {
            rendered: text,
            source: Source::Raw,
        }
    }

    pub fn owned(message: OwnedMessage) -> Result<Self, String> {
        Self::from_message(message, None)
    }

    pub fn with_detail(message: OwnedMessage, detail: String) -> Result<Self, String> {
        Self::from_message(message, Some(detail))
    }

    pub fn with_detail_block(message: OwnedMessage, detail: String) -> Result<Self, String> {
        Self::from_message_with_separator(message, Some(detail), DetailSeparator::Paragraph)
    }

    fn from_message(message: OwnedMessage, opaque_detail: Option<String>) -> Result<Self, String> {
        Self::from_message_with_separator(message, opaque_detail, DetailSeparator::Colon)
    }

    fn from_message_with_separator(
        message: OwnedMessage,
        opaque_detail: Option<String>,
        detail_separator: DetailSeparator,
    ) -> Result<Self, String> {
        let rendered = render(
            &message,
            opaque_detail.as_deref(),
            detail_separator,
            presentation::preferences().language,
        )?;
        Ok(Self {
            rendered,
            source: Source::Owned {
                message,
                opaque_detail,
                detail_separator,
            },
        })
    }

    pub fn as_str(&self) -> &str {
        &self.rendered
    }

    /// A legacy async warning may clear only a raw notice it originally wrote.
    /// Equal rendered text from an owned descriptor never establishes ownership.
    pub fn raw_text(&self) -> Option<&str> {
        matches!(self.source, Source::Raw).then_some(self.as_str())
    }

    pub fn refresh(&mut self) -> Result<(), String> {
        if let Source::Owned {
            message,
            opaque_detail,
            detail_separator,
        } = &self.source
        {
            let rendered = render(
                message,
                opaque_detail.as_deref(),
                *detail_separator,
                presentation::preferences().language,
            )?;
            self.rendered = rendered;
        }
        Ok(())
    }
}

fn append_detail(
    mut heading: String,
    detail: Option<&str>,
    detail_separator: DetailSeparator,
) -> String {
    if let Some(detail) = detail {
        heading.push_str(match detail_separator {
            DetailSeparator::Colon => ": ",
            DetailSeparator::Paragraph => "\n\n",
        });
        heading.push_str(detail);
    }
    heading
}

fn render(
    message: &OwnedMessage,
    detail: Option<&str>,
    detail_separator: DetailSeparator,
    language: Language,
) -> Result<String, String> {
    let heading = message.render(language)?;
    Ok(append_detail(heading, detail, detail_separator))
}

fn fallback_render(
    message: &OwnedMessage,
    detail: Option<&str>,
    detail_separator: DetailSeparator,
) -> String {
    render(message, detail, detail_separator, Language::English).unwrap_or_else(|_| {
        // Avoid leaking raw dotted catalog keys if English template rendering fails.
        let heading = crate::navigation::CATALOG
            .text(Language::English, message.key())
            .unwrap_or("Notice unavailable")
            .to_owned();
        append_detail(heading, detail, detail_separator)
    })
}

impl From<String> for Notice {
    fn from(value: String) -> Self {
        Self::raw(value)
    }
}
impl From<&str> for Notice {
    fn from(value: &str) -> Self {
        Self::raw(value.to_owned())
    }
}

impl Deref for Notice {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Notice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.rendered, formatter)
    }
}

impl fmt::Debug for Notice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.rendered, formatter)
    }
}

impl PartialEq for Notice {
    fn eq(&self, other: &Self) -> bool {
        match (&self.source, &other.source) {
            (Source::Raw, Source::Raw) => self.rendered == other.rendered,
            (Source::Owned { .. }, Source::Owned { .. }) => self.source == other.source,
            _ => false,
        }
    }
}
impl Eq for Notice {}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_locale::Preferences;

    #[test]
    fn navigation_constructors_render_and_refresh_from_the_catalog() {
        let german = Preferences {
            language: Language::German,
            ..Preferences::default()
        };
        presentation::with_preferences(&Preferences::default(), || {
            let mut plain = Notice::navigation_text("notice.chat_required");
            assert_eq!(plain.as_str(), "Open a chat before attaching diagnostics.");
            assert!(plain.is_navigation("notice.chat_required"));
            assert!(plain.raw_text().is_none());

            let mut detailed = Notice::navigation_detail("recovery.error.read", "disk offline");
            assert_eq!(
                detailed.as_str(),
                "Could not read saved windows: disk offline"
            );

            let block = Notice::navigation_block(
                "notice.field_display_failed",
                &[],
                Some("glyph failed".to_owned()),
            );
            assert!(block.as_str().ends_with("\n\nglyph failed"));

            let plural = Notice::navigation_plural(
                "notice.recovered_video_paths",
                2,
                &[("count", "2")],
                None,
            );
            assert!(plural.as_str().contains("2 videos"));

            presentation::with_preferences(&german, || {
                plain.refresh().unwrap();
                detailed.refresh().unwrap();
                assert_eq!(
                    plain.as_str(),
                    "Öffnen Sie einen Chat, bevor Sie Diagnosedaten anhängen."
                );
                assert_eq!(
                    detailed.as_str(),
                    "Die gespeicherten Fenster konnten nicht gelesen werden: disk offline"
                );
            });
        });
    }

    #[test]
    fn fallback_render_preserves_english_heading_and_opaque_detail() {
        let message = OwnedMessage::new(
            &crate::navigation::CATALOG,
            "notice.chat_required",
            &[],
            None,
        );
        assert_eq!(
            fallback_render(&message, Some("raw detail"), DetailSeparator::Colon),
            "Open a chat before attaching diagnostics.: raw detail"
        );
        let invalid = OwnedMessage::new(
            &crate::navigation::CATALOG,
            "notice.recovered_video_paths",
            &[],
            Some(2),
        );
        assert_eq!(
            fallback_render(&invalid, Some("raw detail"), DetailSeparator::Paragraph),
            "Notice unavailable\n\nraw detail"
        );
    }
}
