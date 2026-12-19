//! Source text remains the application's committed text; preedit is transient (never copied, saved,
//! or added to undo history). Each protocol transaction binds to its enabling target and revision
//! so a later focus or content revision cannot receive stale edits.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub identity: u64,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    #[default]
    Normal,
    Search,
    Password,
    Terminal,
    Email,
    Url,
    Number,
}

/// A text cursor rectangle in logical coordinates of its owning surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorRectangle {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// A protocol-sized window into committed UTF-8 text, not the whole document.
/// Cursor and anchor are byte offsets into this window. Sensitive targets
/// supply no surrounding text, even while their characters are revealed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurroundingText {
    pub text: String,
    pub cursor: u32,
    pub anchor: u32,
}

/// The current request for input. Omitted context withdraws the editable target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub target: Target,
    pub purpose: Purpose,
    pub sensitive: bool,
    pub cursor_rectangle: CursorRectangle,
    pub surrounding: Option<SurroundingText>,
}

/// Negative cursor hides cursor; adapters validate other offsets on UTF-8 boundaries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preedit {
    pub text: String,
    pub cursor_begin: i32,
    pub cursor_end: i32,
}

/// Missing preedit clears previous preedit; empty commit is distinct from no commit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub delete_before: u32,
    pub delete_after: u32,
    pub commit: Option<String>,
    pub preedit: Option<Preedit>,
}

/// A completed update with the locally attested target and protocol serial.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transaction {
    pub target: Target,
    pub serial: u32,
    pub update: Update,
}

/// Wayland's surrounding-text limit, in UTF-8 bytes.
pub const MAX_SURROUNDING_BYTES: usize = 4000; // theme-ratchet: content

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    Boundary,
    Window,
    Sensitive,
    Preedit,
    Text,
    Stale,
}

/// The protocol window plus its offset in the unchanged source. This offset
/// stays local: the engine sees only `surrounding`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub surrounding: SurroundingText,
    pub source_start: usize,
}

impl Window {
    pub fn new(source: &str, cursor: usize, anchor: usize) -> Result<Self, Invalid> {
        if !source.is_char_boundary(cursor) || !source.is_char_boundary(anchor) {
            return Err(Invalid::Boundary);
        }
        let low = cursor.min(anchor);
        let high = cursor.max(anchor);
        if high - low > MAX_SURROUNDING_BYTES {
            return Err(Invalid::Window);
        }
        let spare = MAX_SURROUNDING_BYTES - (high - low);
        let mut start = low.saturating_sub(spare / 2);
        while !source.is_char_boundary(start) {
            start += 1;
        }
        let mut end = source.len().min(start + MAX_SURROUNDING_BYTES);
        while !source.is_char_boundary(end) {
            end -= 1;
        }
        if end < high {
            return Err(Invalid::Window);
        }
        // Use spare space at either document edge without splitting a scalar.
        start = end.saturating_sub(MAX_SURROUNDING_BYTES).min(start);
        while !source.is_char_boundary(start) {
            start += 1;
        }
        Ok(Self {
            surrounding: SurroundingText {
                text: source[start..end].to_owned(),
                cursor: (cursor - start) as u32,
                anchor: (anchor - start) as u32,
            },
            source_start: start,
        })
    }
}

impl Preedit {
    pub fn validate(&self) -> Result<(), Invalid> {
        if self.text.contains('\0') {
            return Err(Invalid::Preedit);
        }
        if self.cursor_begin == -1 && self.cursor_end == -1 {
            return Ok(());
        }
        for offset in [self.cursor_begin, self.cursor_end] {
            let offset = usize::try_from(offset).map_err(|_| Invalid::Preedit)?;
            if !self.text.is_char_boundary(offset) {
                return Err(Invalid::Preedit);
            }
        }
        Ok(())
    }
}

impl Context {
    pub fn validate(&self) -> Result<(), Invalid> {
        if self.sensitive || self.purpose == Purpose::Password {
            return Err(Invalid::Sensitive);
        }
        if self.cursor_rectangle.width < 0 || self.cursor_rectangle.height < 0 {
            return Err(Invalid::Window);
        }
        if let Some(text) = &self.surrounding {
            if text.text.len() > MAX_SURROUNDING_BYTES || text.text.contains('\0') {
                return Err(Invalid::Window);
            }
            for offset in [text.cursor, text.anchor] {
                if !text.text.is_char_boundary(offset as usize) {
                    return Err(Invalid::Boundary);
                }
            }
        }
        Ok(())
    }
}

/// Ordered backwards from source end so applying one preserves earlier offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub range: std::ops::Range<usize>,
    pub text: String,
}

/// A validated plan containing only changed ranges and transient preedit.
/// Preedit-only and clear-only batches allocate no committed source bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditPlan {
    pub replacements: Vec<Replacement>,
    pub cursor: usize,
    pub anchor: usize,
    pub preedit: Option<Preedit>,
    pub committed: bool,
}
impl EditPlan {
    /// Apply immediately to the source validated by `apply`, before any other
    /// edit or revision change. Document adapters may apply these same ranges
    /// to their own text storage instead.
    pub fn apply_to(&self, source: &mut String) {
        for edit in &self.replacements {
            source.replace_range(edit.range.clone(), &edit.text);
        }
    }
}

pub fn apply(
    source: &str,
    cursor: usize,
    anchor: usize,
    context: &Context,
    transaction: &Transaction,
) -> Result<EditPlan, Invalid> {
    context.validate()?;
    if transaction.target != context.target {
        return Err(Invalid::Stale);
    }
    if !source.is_char_boundary(cursor) || !source.is_char_boundary(anchor) {
        return Err(Invalid::Boundary);
    }
    let bounds = if let Some(surrounding) = &context.surrounding {
        let start = cursor
            .checked_sub(surrounding.cursor as usize)
            .ok_or(Invalid::Window)?;
        let end = start
            .checked_add(surrounding.text.len())
            .ok_or(Invalid::Window)?;
        if start.checked_add(surrounding.anchor as usize) != Some(anchor)
            || source.get(start..end) != Some(surrounding.text.as_str())
        {
            return Err(Invalid::Stale);
        }
        start..end
    } else {
        if transaction.update.delete_before != 0 || transaction.update.delete_after != 0 {
            return Err(Invalid::Window);
        }
        0..source.len()
    };
    let update = &transaction.update;
    if let Some(preedit) = &update.preedit {
        preedit.validate()?;
    }
    if update
        .commit
        .as_ref()
        .is_some_and(|text| text.contains('\0'))
    {
        return Err(Invalid::Text);
    }
    let low = cursor.min(anchor);
    let high = cursor.max(anchor);
    // Delete lengths exclude the selection and refer to the advertised window.
    let start = low
        .checked_sub(update.delete_before as usize)
        .ok_or(Invalid::Window)?;
    let end = high
        .checked_add(update.delete_after as usize)
        .ok_or(Invalid::Window)?;
    if start < bounds.start || end > bounds.end {
        return Err(Invalid::Window);
    }
    if !source.is_char_boundary(start) || !source.is_char_boundary(end) {
        return Err(Invalid::Boundary);
    }
    let mut replacements = Vec::new();
    let (cursor, anchor) = if let Some(commit) = &update.commit {
        if &source[start..end] != commit {
            replacements.push(Replacement {
                range: start..end,
                text: commit.clone(),
            });
        }
        let caret = start + commit.len();
        (caret, caret)
    } else {
        if high != end {
            replacements.push(Replacement {
                range: high..end,
                text: String::new(),
            });
        }
        if start != low {
            replacements.push(Replacement {
                range: start..low,
                text: String::new(),
            });
        }
        (cursor - (low - start), anchor - (low - start))
    };
    Ok(EditPlan {
        replacements,
        cursor,
        anchor,
        preedit: update.preedit.clone().filter(|p| !p.text.is_empty()),
        committed: update.commit.is_some() || update.delete_before != 0 || update.delete_after != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn context(source: &str, cursor: usize, anchor: usize) -> Context {
        Context {
            target: Target {
                identity: 9,
                revision: 1,
            },
            purpose: Purpose::Normal,
            sensitive: false,
            cursor_rectangle: CursorRectangle::default(),
            surrounding: Some(Window::new(source, cursor, anchor).unwrap().surrounding),
        }
    }
    #[test]
    fn deletes_around_selection_then_commits_original_utf8_bytes() {
        let text = "aé選択界z";
        let context = context(text, 9, 3);
        let transaction = Transaction {
            target: context.target,
            serial: 1,
            update: Update {
                delete_before: 2,
                delete_after: 3,
                commit: Some("e\u{301}".into()),
                preedit: Some(Preedit {
                    text: "候補".into(),
                    cursor_begin: 0,
                    cursor_end: 6,
                }),
            },
        };
        let applied = apply(text, 9, 3, &context, &transaction).unwrap();
        let mut edited = text.to_owned();
        applied.apply_to(&mut edited);
        assert_eq!(edited, "ae\u{301}z");
        assert_eq!(applied.cursor, 4);
        assert_eq!(applied.preedit.unwrap().text, "候補");
    }
    #[test]
    fn preedit_only_and_clear_only_plans_have_no_committed_source_edits() {
        let text = "界".repeat(100_000);
        let context = context(&text, 6000, 6000);
        let mut tx = Transaction {
            target: context.target,
            serial: 1,
            update: Update {
                preedit: Some(Preedit {
                    text: "候補".into(),
                    cursor_begin: 0,
                    cursor_end: 6,
                }),
                ..Update::default()
            },
        };
        let plan = apply(&text, 6000, 6000, &context, &tx).unwrap();
        assert!(plan.replacements.is_empty());
        assert!(!plan.committed);
        tx.update = Update::default();
        let plan = apply(&text, 6000, 6000, &context, &tx).unwrap();
        assert!(plan.replacements.is_empty());
        assert!(plan.preedit.is_none());
    }
    #[test]
    fn committed_text_is_not_limited_to_the_surrounding_window_budget() {
        let context = context("", 0, 0);
        let tx = Transaction {
            target: context.target,
            serial: 1,
            update: Update {
                commit: Some("界".repeat(2000)),
                ..Update::default()
            },
        };
        assert_eq!(
            apply("", 0, 0, &context, &tx).unwrap().replacements[0]
                .text
                .len(),
            6000
        );
    }
    #[test]
    fn invalid_preedit_or_partial_scalar_rejects_the_entire_edit() {
        let context = context("aéz", 3, 3);
        let mut transaction = Transaction {
            target: context.target,
            serial: 2,
            update: Update {
                delete_before: 1,
                commit: Some("lost".into()),
                ..Update::default()
            },
        };
        assert_eq!(
            apply("aéz", 3, 3, &context, &transaction),
            Err(Invalid::Boundary)
        );
        transaction.update.delete_before = 2;
        transaction.update.preedit = Some(Preedit {
            text: "界".into(),
            cursor_begin: 1,
            cursor_end: 3,
        });
        assert_eq!(
            apply("aéz", 3, 3, &context, &transaction),
            Err(Invalid::Preedit)
        );
        transaction.update.preedit = None;
        transaction.target.revision += 1;
        assert_eq!(
            apply("aéz", 3, 3, &context, &transaction),
            Err(Invalid::Stale)
        );
    }
    #[test]
    fn bounded_window_maps_deletion_back_to_source_and_keeps_boundaries() {
        let text = "界".repeat(4000);
        let context = context(&text, 6000, 6003);
        let window = Window::new(&text, 6000, 6003).unwrap();
        assert!(window.source_start > 0);
        assert!(window.surrounding.text.len() <= 4000);
        let tx = Transaction {
            target: context.target,
            serial: 1,
            update: Update {
                delete_before: 3,
                delete_after: 3,
                ..Update::default()
            },
        };
        let result = apply(&text, 6000, 6003, &context, &tx).unwrap();
        let mut edited = text.clone();
        result.apply_to(&mut edited);
        assert_eq!(edited.len(), text.len() - 6);
        assert_eq!((result.cursor, result.anchor), (5997, 6000));
        assert!(Window::new(&text, 0, 6000).is_err());
    }
    #[test]
    fn empty_commit_replaces_selection_and_sensitive_context_never_applies() {
        let mut context = context("abc", 2, 0);
        let tx = Transaction {
            target: context.target,
            serial: 1,
            update: Update {
                commit: Some(String::new()),
                ..Update::default()
            },
        };
        let mut edited = "abc".to_owned();
        apply("abc", 2, 0, &context, &tx)
            .unwrap()
            .apply_to(&mut edited);
        assert_eq!(edited, "c");
        context.sensitive = true;
        context.surrounding = None;
        assert_eq!(apply("abc", 2, 0, &context, &tx), Err(Invalid::Sensitive));
    }
}
