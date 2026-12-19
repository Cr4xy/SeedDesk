//! Text somebody outside SeedDesk wrote, as a value SeedDesk's own records
//! carry.
//!
//! An external asset repository is somebody else's: its servers, its build
//! output, its catalogue and what its apps print are its text, not SeedDesk's.
//! Agents read the records that carry such text — the Mutator's component
//! logs and the session journal — so each such value is one JSON object that
//! names it as that, with JSON escaping its quotes and line breaks so it can
//! neither end its value nor start a record of its own. The Mutator, the
//! broker and the render daemon all render it here, so chats read one form
//! that differs only in the name: `external_repository_text` where the writer
//! knows the repository is somebody else's, `repository_text` where it does
//! not. The render daemon does not: a theme without granted permissions
//! reaches it the same way from either kind of repository.

/// Max unescaped bytes kept by [`external_repository_value`] and [`repository_value`]; even
/// worst-case escaped control bytes stay well below journald's line-split limit.
pub const EXTERNAL_REPOSITORY_TEXT_BYTES: usize = 4096;

fn labelled(name: &str, text: &str, bytes: usize) -> String {
    let mut end = text.len().min(EXTERNAL_REPOSITORY_TEXT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{{\"{name}\":{},\"bytes\":{bytes}}}",
        serde_json::Value::from(&text[..end])
    )
}

/// Formats `{"external_repository_text":...,"bytes":<bytes>}`, truncating text at
/// `EXTERNAL_REPOSITORY_TEXT_BYTES` on a char boundary while preserving the caller's full `bytes`
/// count.
#[must_use]
pub fn external_repository_value(text: &str, bytes: usize) -> String {
    labelled("external_repository_text", text, bytes)
}

/// Like [`external_repository_value`] with key `"repository_text"`, used for an asset repository
/// when ownership (external vs person-developed) is unknown.
#[must_use]
pub fn repository_value(text: &str, bytes: usize) -> String {
    labelled("repository_text", text, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_holds_the_texts_first_bytes_on_a_character_boundary() {
        assert_eq!(
            external_repository_value("say \"hi\"\n", 9),
            r#"{"external_repository_text":"say \"hi\"\n","bytes":9}"#
        );
        assert_eq!(
            repository_value("say \"hi\"\n", 9),
            r#"{"repository_text":"say \"hi\"\n","bytes":9}"#
        );
        // 4,095 bytes, then a character of three bytes that crosses the cut.
        let text = format!("{}€", "a".repeat(EXTERNAL_REPOSITORY_TEXT_BYTES - 1));
        assert_eq!(text.len(), 4098);
        assert_eq!(
            external_repository_value(&text, 9000),
            format!(
                r#"{{"external_repository_text":"{}","bytes":9000}}"#,
                "a".repeat(EXTERNAL_REPOSITORY_TEXT_BYTES - 1)
            )
        );
    }
}
