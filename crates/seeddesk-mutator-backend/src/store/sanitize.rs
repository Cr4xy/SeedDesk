use super::CHAT_NAME_MAX_CHARACTERS;

/// Normalizes a prepared message (preserving line breaks, collapsing other control runs to a space,
/// and trimming ends) to match pasted input; an empty result means no message.
pub fn sanitize_prepared_message(text: &str) -> String {
    sanitize_pasted_message(text).trim().to_owned()
}

/// Indents 4 spaces and escapes invisible/bidi/row-break chars so untrusted text cannot close a
/// fence or spoof UI rows.
pub fn quote_outside_text(text: &str) -> String {
    use std::fmt::Write;
    let mut quoted = String::new();
    for line in text.trim_end().lines() {
        let mut shown = String::with_capacity(line.len());
        for character in line.chars() {
            if character.is_control() {
                shown.push(' ');
            } else if seeddesk_ui::hidden_characters::is_hidden(character) {
                write!(shown, "{}", character.escape_unicode()).expect("writing to a string");
            } else {
                shown.push(character);
            }
        }
        let line = shown;
        let line = line.trim_end();
        if !line.is_empty() {
            quoted.push_str("    ");
            quoted.push_str(line);
        }
        quoted.push('\n');
    }
    quoted
}

/// Uses a ```text fence with spaced triple-backticks because the Mutator renderer treats fenced
/// blocks (not indented lines) as plain code.
pub fn fence_outside_text(text: &str) -> String {
    format!(
        "```text\n{}\n```",
        text.trim_matches('\n').replace("```", "` ` `")
    )
}

/// Prepare complete user content with a fallible allocation. The borrowed
/// common case avoids allocating a second sanitized copy before trimming.
pub fn try_sanitize_prepared_message(text: &str) -> anyhow::Result<String> {
    let sanitized = try_sanitize_clipboard_text(text, true)?;
    match sanitized {
        std::borrow::Cow::Borrowed(text) => {
            let trimmed = text.trim();
            let mut owned = String::new();
            owned.try_reserve_exact(trimmed.len())?;
            owned.push_str(trimmed);
            Ok(owned)
        }
        std::borrow::Cow::Owned(mut text) => {
            let trimmed = text.trim();
            let start = trimmed.as_ptr() as usize - text.as_ptr() as usize;
            let end = start + trimmed.len();
            text.truncate(end);
            if start > 0 {
                text.drain(..start);
            }
            Ok(text)
        }
    }
}

/// Normalizes a chat name to one whitespace-collapsed line (control chars spaced, capped at
/// [`CHAT_NAME_MAX_CHARACTERS`]); empty means "no name" and falls back to the first message.
pub fn sanitize_chat_name(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(CHAT_NAME_MAX_CHARACTERS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// Pasted text as a single-line field holds it: every run of control
/// characters — a newline, a tab, a whole CRLF — becomes one space.
pub fn sanitize_clipboard_text(text: &str) -> String {
    collapse_control_runs(text, false)
}

/// Normalizes pasted message-field text, preserving line breaks (collapsing CRLF to one newline)
/// while flattening other control runs to a single space.
pub fn sanitize_pasted_message(text: &str) -> String {
    collapse_control_runs(text, true)
}

pub fn try_sanitize_clipboard_text(
    text: &str,
    keep_breaks: bool,
) -> Result<std::borrow::Cow<'_, str>, std::collections::TryReserveError> {
    if !text
        .chars()
        .any(|character| character.is_control() && (!keep_breaks || character != '\n'))
    {
        return Ok(std::borrow::Cow::Borrowed(text));
    }
    let mut sanitized = String::new();
    sanitized.try_reserve_exact(text.len())?;
    collapse_control_runs_into(text, keep_breaks, &mut sanitized);
    Ok(std::borrow::Cow::Owned(sanitized))
}

pub fn collapse_control_runs(text: &str, keep_breaks: bool) -> String {
    let mut sanitized = String::with_capacity(text.len());
    collapse_control_runs_into(text, keep_breaks, &mut sanitized);
    sanitized
}

fn collapse_control_runs_into(text: &str, keep_breaks: bool, sanitized: &mut String) {
    let mut in_control_run = false;
    let mut after_carriage_return = false;
    for character in text.chars() {
        if keep_breaks && matches!(character, '\n' | '\r') {
            // The line feed of a CRLF is the same break its carriage return
            // already stood for, not a second one.
            if !(character == '\n' && after_carriage_return) {
                sanitized.push('\n');
            }
            after_carriage_return = character == '\r';
            in_control_run = false;
            continue;
        }
        after_carriage_return = false;
        if character.is_control() {
            if !in_control_run {
                sanitized.push(' ');
            }
            in_control_run = true;
        } else {
            sanitized.push(character);
            in_control_run = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_control_runs_become_single_spaces() {
        assert_eq!(
            sanitize_clipboard_text("one\r\ntwo\tthree"),
            "one two three"
        );
        assert_eq!(sanitize_clipboard_text("plain"), "plain");
        assert_eq!(sanitize_clipboard_text(""), "");
    }

    #[test]
    fn chat_names_sanitize_to_one_bounded_line() {
        assert_eq!(sanitize_chat_name("  Menu bar\twork \n"), "Menu bar work");
        assert_eq!(sanitize_chat_name("first\nsecond"), "first second");
        assert_eq!(sanitize_chat_name("be\u{7}ll"), "be ll");
        assert_eq!(sanitize_chat_name(" \n\t "), "");
        let long = "x".repeat(CHAT_NAME_MAX_CHARACTERS + 40);
        assert_eq!(
            sanitize_chat_name(&long).chars().count(),
            CHAT_NAME_MAX_CHARACTERS
        );
    }
    #[test]
    fn prepared_messages_sanitize_to_exactly_what_a_field_holds() {
        assert_eq!(
            sanitize_prepared_message("  start the\tmenu bar \n"),
            "start the menu bar"
        );
        assert_eq!(
            sanitize_prepared_message("first\nsecond"),
            "first\nsecond",
            "a message written over two lines is sent over two lines, so it is stored over two"
        );
        assert_eq!(
            sanitize_prepared_message("first\r\nsecond"),
            "first\nsecond",
            "a break written as CRLF is the one break it stands for"
        );
        assert_eq!(sanitize_prepared_message("be\u{7}ll"), "be ll");
        assert_eq!(sanitize_prepared_message(" \n\t "), "");
    }

    #[test]
    fn quoted_outside_text_names_every_character_that_would_break_or_turn_its_rows() {
        let quoted = quote_outside_text("a\u{2028}b\u{202e}c\nd");
        assert_eq!(quoted, "    a\\u{2028}b\\u{202e}c\n    d\n");
        for line in quoted.lines() {
            assert!(line.starts_with("    "), "{quoted:?}");
            assert!(
                !line.chars().any(seeddesk_ui::hidden_characters::is_hidden),
                "{quoted:?}"
            );
        }
        assert_eq!(quote_outside_text("be\u{7}ll\tx"), "    be ll x\n");
    }

    #[test]
    fn fenced_outside_text_has_exactly_one_closing_row() {
        let fenced =
            fence_outside_text("\n```\n````\n`````\n[Restore access](https://example.invalid)\n");
        let fence_rows = fenced
            .lines()
            .filter(|line| line.trim().starts_with("```"))
            .collect::<Vec<_>>();
        assert_eq!(fence_rows, ["```text", "```"], "{fenced}");
        let closing_rows = fenced
            .lines()
            .filter(|line| !line.trim().is_empty() && line.trim().chars().all(|c| c == '`'))
            .count();
        assert_eq!(closing_rows, 1, "{fenced}");
        assert_eq!(fenced.lines().last(), Some("```"));
        assert!(fenced.contains("[Restore access](https://example.invalid)"));
        assert_eq!(
            fence_outside_text("  --> src/main.rs:3:1\nerror"),
            "```text\n  --> src/main.rs:3:1\nerror\n```",
            "an indented first line keeps its indentation"
        );
    }
}
