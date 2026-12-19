//! Owner-backed Text operations. The bridge holds metadata, never a document.
use super::{Message, Value};
use unicode_segmentation::UnicodeSegmentation;

/// AT-SPI offsets count Unicode scalar values, not bytes or grapheme clusters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharacterSelection {
    pub anchor: i32,
    pub cursor: i32,
}

/// Current owner facts. A revision identifies content; caret/selection may
/// change at the same revision. An unrepresentable document is unavailable,
/// never silently shortened to fit AT-SPI's signed 32-bit offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextState {
    pub revision: u64,
    pub characters: i32,
    pub caret: Option<i32>,
    pub selection: Option<CharacterSelection>,
    pub editable: bool,
}
impl TextState {
    pub fn valid(self) -> bool {
        self.characters >= 0
            && self
                .caret
                .is_none_or(|v| (0..=self.characters).contains(&v))
            && self.selection.is_none_or(|s| {
                (0..=self.characters).contains(&s.anchor)
                    && (0..=self.characters).contains(&s.cursor)
            })
    }
}

/// Exact changes in application order, with offsets in the intermediate
/// content immediately before each edit. Deleted text is supplied by its
/// owner while it still exists; the bridge never reconstructs it from a copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextChange {
    Insert { offset: i32, text: String },
    Delete { offset: i32, text: String },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextUpdate {
    pub control_id: String,
    pub before_revision: u64,
    pub revision: u64,
    pub changes: Vec<TextChange>,
}

/// A query is answered by the application on the thread owning the current
/// model. The owner must compare revision before reading and return Stale
/// rather than apply offsets to a different version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextQuery {
    pub revision: u64,
    pub kind: TextQueryKind,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextQueryKind {
    Range {
        start: i32,
        end: i32,
    },
    Character {
        offset: i32,
    },
    StringAtOffset {
        offset: i32,
        granularity: u32,
        legacy: bool,
    },
    CharacterExtents {
        offset: i32,
    },
    RangeExtents {
        start: i32,
        end: i32,
    },
    OffsetAtPoint {
        x: i32,
        y: i32,
    },
}

/// A rectangle in window-local logical pixels. None means unavailable or
/// offscreen. Wayland applications do not guess their global screen origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextRectangle {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextAnswer {
    Text(String),
    Character(char),
    Span { text: String, start: i32, end: i32 },
    Rectangle(Option<TextRectangle>),
    Offset(Option<i32>),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextError {
    Stale,
    Unavailable,
    Invalid,
    Secret,
}
impl TextError {
    pub(super) fn reply(self, call: &Message) -> Message {
        let (name, reason) = match self {
            Self::Stale => (
                "org.freedesktop.DBus.Error.Failed",
                "text changed before this query; read its current state again",
            ),
            Self::Unavailable => (
                "org.freedesktop.DBus.Error.NotSupported",
                "this text is unavailable",
            ),
            Self::Invalid => (
                "org.freedesktop.DBus.Error.InvalidArgs",
                "invalid text query or owner reply",
            ),
            Self::Secret => (
                "org.freedesktop.DBus.Error.AccessDenied",
                "secret text is not accessible",
            ),
        };
        Message::error_to(call, name, reason)
    }
}
impl TextQuery {
    /// Contiguous-text helper (Unicode words/sentences, unwrapped logical lines/paragraphs); rope,
    /// terminal, and wrapped-layout owners must answer from their own indexes/layout. Copies only
    /// the requested span without building a full char vector or document cache.
    pub fn answer(&self, revision: u64, text: &str) -> Result<TextAnswer, TextError> {
        if self.revision != revision {
            return Err(TextError::Stale);
        }
        let count = i32::try_from(text.chars().count()).map_err(|_| TextError::Unavailable)?;
        let range = |start: i32, end: i32| {
            let end = if end == -1 { count } else { end };
            if start < 0 || end < start || end > count {
                return Err(TextError::Invalid);
            }
            Ok(text
                .chars()
                .skip(start as usize)
                .take((end - start) as usize)
                .collect::<String>())
        };
        match self.kind {
            TextQueryKind::Range { start, end } => range(start, end).map(TextAnswer::Text),
            TextQueryKind::Character { offset } => {
                if !(0..count).contains(&offset) {
                    return Err(TextError::Invalid);
                }
                text.chars()
                    .nth(offset as usize)
                    .map(TextAnswer::Character)
                    .ok_or(TextError::Invalid)
            }
            TextQueryKind::StringAtOffset { .. } => {
                let (span, before, after) =
                    self.boundary_window(revision, count, 0, text, count)?;
                debug_assert!(
                    !before && !after,
                    "a full document has all boundary context"
                );
                let (start, end) = (span.start, span.end);
                Ok(TextAnswer::Span {
                    text: range(start, end)?,
                    start,
                    end,
                })
            }
            TextQueryKind::CharacterExtents { .. } | TextQueryKind::RangeExtents { .. } => {
                Ok(TextAnswer::Rectangle(None))
            }
            TextQueryKind::OffsetAtPoint { .. } => Ok(TextAnswer::Offset(None)),
        }
    }

    /// Returns (scalar_span, needs_before, needs_after); use span only when both flags are false.
    /// text must start at 0 or after a hard LF (not soft wrap) and end at EOF or after a hard LF.
    pub fn boundary_in_window(
        &self,
        revision: u64,
        characters: i32,
        window_start: i32,
        text: &str,
    ) -> Result<(std::ops::Range<i32>, bool, bool), TextError> {
        if self.revision != revision {
            return Err(TextError::Stale);
        }
        let count = i32::try_from(text.chars().count()).map_err(|_| TextError::Unavailable)?;
        self.boundary_window(revision, characters, window_start, text, count)
    }

    // The contiguous answer already counted its text. Both entry points share
    // validation and string_span without another whole-document count there.
    fn boundary_window(
        &self,
        revision: u64,
        characters: i32,
        window_start: i32,
        text: &str,
        window_characters: i32,
    ) -> Result<(std::ops::Range<i32>, bool, bool), TextError> {
        if self.revision != revision {
            return Err(TextError::Stale);
        }
        let TextQueryKind::StringAtOffset {
            offset,
            granularity,
            legacy,
        } = self.kind
        else {
            return Err(TextError::Invalid);
        };
        let window_end = window_start
            .checked_add(window_characters)
            .ok_or(TextError::Invalid)?;
        if characters < 0
            || window_start < 0
            || window_end > characters
            || !(window_start..=window_end).contains(&offset)
            || (offset == window_end && offset != characters)
            || (!legacy && granularity > 4)
            || (legacy && granularity > 6)
            || (window_end < characters && !text.ends_with('\n'))
        {
            return Err(TextError::Invalid);
        }
        if offset == characters {
            return Ok((offset..offset, false, false));
        }
        if granularity == 0 {
            return Ok((offset..offset + 1, false, false));
        }
        let (start, end) = string_span(
            text,
            offset - window_start,
            window_characters,
            granularity,
            legacy,
        );
        Ok((
            window_start + start..window_start + end,
            start == 0 && window_start != 0,
            end == window_characters && window_end != characters,
        ))
    }

    pub(super) fn reply(&self, call: &Message, result: Result<TextAnswer, TextError>) -> Message {
        if matches!(&result,Ok(TextAnswer::Text(text)|TextAnswer::Span{text,..}) if text.contains('\0'))
        {
            return TextError::Unavailable.reply(call);
        }
        let values = match result {
            Err(error) => return error.reply(call),
            Ok(TextAnswer::Text(text)) if matches!(self.kind, TextQueryKind::Range { start, end } if end == -1 || i32::try_from(text.chars().count()) == Ok(end-start)) =>
            {
                vec![Value::Str(text)]
            }
            Ok(TextAnswer::Character(c))
                if matches!(self.kind, TextQueryKind::Character { .. }) =>
            {
                vec![Value::I32(c as i32)]
            }
            Ok(TextAnswer::Span { text, start, end })
                if matches!(self.kind, TextQueryKind::StringAtOffset { .. })
                    && !text.contains('\0')
                    && start >= 0
                    && end >= start
                    && i32::try_from(text.chars().count()) == Ok(end - start) =>
            {
                vec![Value::Str(text), Value::I32(start), Value::I32(end)]
            }
            Ok(TextAnswer::Rectangle(rectangle))
                if matches!(
                    self.kind,
                    TextQueryKind::CharacterExtents { .. } | TextQueryKind::RangeExtents { .. }
                ) =>
            {
                let r = rectangle.unwrap_or(TextRectangle {
                    x: -1,
                    y: -1,
                    width: -1,
                    height: -1,
                });
                if rectangle.is_some() && (r.width < 0 || r.height < 0) {
                    return TextError::Invalid.reply(call);
                }
                let values = vec![
                    Value::I32(r.x),
                    Value::I32(r.y),
                    Value::I32(r.width),
                    Value::I32(r.height),
                ];
                if matches!(self.kind, TextQueryKind::RangeExtents { .. }) {
                    vec![Value::Struct(values)]
                } else {
                    values
                }
            }
            Ok(TextAnswer::Offset(offset))
                if matches!(self.kind, TextQueryKind::OffsetAtPoint { .. })
                    && offset.is_none_or(|offset| offset >= 0) =>
            {
                vec![Value::I32(offset.unwrap_or(-1))]
            }
            _ => return TextError::Invalid.reply(call),
        };
        let mut reply = Message::reply_to(call);
        reply.body = values;
        reply
    }
}

// Work is proportional to a requested boundary lookup, never paid per edit.
// Stream segment boundaries; do not allocate a vector of the document's chars.
fn string_span(text: &str, offset: i32, count: i32, granularity: u32, legacy: bool) -> (i32, i32) {
    if offset == count {
        return (count, count);
    }
    if granularity == 0 {
        return (offset, offset + 1);
    }
    let family = if legacy {
        match granularity {
            1 | 2 => 1,
            3 | 4 => 2,
            _ => 3,
        }
    } else {
        granularity
    };
    let segments: Box<dyn Iterator<Item = &str> + '_> = match family {
        1 => Box::new(text.split_word_bounds()),
        2 => Box::new(text.split_sentence_bounds()),
        _ => Box::new(text.split_inclusive('\n')),
    };
    let mut position = 0;
    let mut previous = 0;
    for segment in segments {
        let length = segment.chars().count() as i32;
        let end = position + length;
        let word = family != 1 || segment.chars().any(char::is_alphanumeric);
        if word {
            // Modern granularities use start-to-next-start, including any
            // intervening separators. Legacy end boundaries are distinct.
            let boundary = if !legacy || granularity % 2 == 1 {
                position
            } else {
                end - segment
                    .chars()
                    .rev()
                    .take_while(|c| {
                        if family == 3 {
                            matches!(*c, '\r' | '\n')
                        } else {
                            c.is_whitespace()
                        }
                    })
                    .count() as i32
            };
            if boundary > offset {
                return (previous, boundary);
            }
            previous = boundary;
        }
        position = end;
    }
    (previous, count)
}
