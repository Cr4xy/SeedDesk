//! Offset-free provider. Only the two source strings are retained, with no
//! per-record table and no pre-expanded algorithmic names.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

use seeddesk_app_media::deflate;
use seeddesk_app_ui::search;
use sha2::{Digest, Sha256};

#[cfg(test)]
pub const UNICODE_VERSION: &str = "18.0.0";
pub(super) const PAGE_SIZE: usize = 64;
const NAMES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/third-party/unicode-18.0.0/DerivedName.txt.gz"
));
const ALIASES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/third-party/unicode-18.0.0/NameAliases.txt.gz"
));

/// A valid Unicode scalar, never a surrogate or a result-list ordinal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scalar(char);

impl Scalar {
    pub fn from_u32(value: u32) -> Option<Self> {
        char::from_u32(value).map(Self)
    }
    pub fn value(self) -> char {
        self.0
    }
    pub fn codepoint(self) -> String {
        format!("U+{:04X}", self.0 as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AliasKind {
    Correction,
    Control,
    Alternate,
    Figment,
    Abbreviation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alias {
    pub name: String,
    pub kind: AliasKind,
}

/// A reviewable scalar. An unnamed/control scalar can have aliases without a
/// formal name. The glyph is `scalar.value()`; rendering support is separate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Character {
    pub scalar: Scalar,
    pub name: Option<String>,
    pub aliases: Vec<Alias>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Error {
    Cancelled,
    Data(String),
    Query(String),
}

pub(super) fn cancelled(cancel: &AtomicBool) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Dataset {
    names: String,
    aliases: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Page {
    pub rows: Vec<Character>,
    pub next: Option<Scalar>,
}

impl Dataset {
    pub fn load(cancel: &AtomicBool) -> Result<Self, Error> {
        cancelled(cancel)?;
        let names = unpack(
            NAMES,
            1_931_286,
            "ac6cf808ea4ee29323031d5ba9449de13da51398a3f5ce401546d8fceb976df7",
        )?;
        cancelled(cancel)?;
        let aliases = unpack(
            ALIASES,
            16_714,
            "3d5cf5e468901b080cd99adf2230061b748083705fe633db43ac8b73ec7a13da",
        )?;
        Self::parse(names, aliases, cancel)
    }

    pub fn parse(names: String, aliases: String, cancel: &AtomicBool) -> Result<Self, Error> {
        let mut end = None;
        for line in records(&names) {
            cancelled(cancel)?;
            let row = NameRow::parse(line)?;
            if end.is_some_and(|last| row.first <= last) {
                return bad("Name ranges overlap or are out of order.");
            }
            end = Some(row.last);
        }
        let mut last = 0;
        for line in records(&aliases) {
            cancelled(cancel)?;
            let row = AliasRow::parse(line)?;
            if (row.scalar.0 as u32) < last {
                return bad("Aliases are out of order.");
            }
            last = row.scalar.0 as u32;
        }
        Ok(Self { names, aliases })
    }

    pub fn search(
        &self,
        typed: &str,
        after: Option<Scalar>,
        cancel: &AtomicBool,
    ) -> Result<Page, Error> {
        // Exact codepoint lookup also reviews valid scalars with no formal name.
        let trimmed = typed.trim();
        if trimmed
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("U+"))
        {
            let scalar = hex(&trimmed[2..]).map_err(|_| {
                Error::Query("Enter a valid Unicode codepoint, such as U+00B1.".into())
            })?;
            if after.is_some() {
                return Ok(Page {
                    rows: Vec::new(),
                    next: None,
                });
            }
            return Ok(Page {
                rows: self.review(&[scalar], cancel)?,
                next: None,
            });
        }
        let query = search::Query::new(typed);
        if query.is_empty() {
            return Ok(Page {
                rows: Vec::new(),
                next: None,
            });
        }
        let mut found = BTreeSet::new();
        for line in records(&self.names) {
            cancelled(cancel)?;
            let row = NameRow::parse(line)?;
            let first = row.first.max(after.map_or(0, |s| s.0 as u32 + 1));
            for value in first..=row.last {
                cancelled(cancel)?;
                if found.len() > PAGE_SIZE && value > *found.last().expect("full page") {
                    break;
                }
                // Match patterns from borrowed spans and six stack bytes.
                // Only the eventual review rows allocate generated names.
                if row.matches(&query, value) {
                    keep(&mut found, value);
                }
            }
        }
        for line in records(&self.aliases) {
            cancelled(cancel)?;
            let row = AliasRow::parse(line)?;
            let value = row.scalar.0 as u32;
            if after.is_none_or(|s| value > s.0 as u32) && matches_name(&query, row.name) {
                keep(&mut found, value);
            }
        }
        let more = found.len() > PAGE_SIZE;
        let ids: Vec<Scalar> = found
            .into_iter()
            .take(PAGE_SIZE)
            .map(|v| Scalar::from_u32(v).expect("validated row"))
            .collect();
        let next = more.then(|| *ids.last().expect("a full page"));
        Ok(Page {
            rows: self.review(&ids, cancel)?,
            next,
        })
    }

    fn review(&self, ids: &[Scalar], cancel: &AtomicBool) -> Result<Vec<Character>, Error> {
        let mut rows: BTreeMap<Scalar, Character> = ids
            .iter()
            .map(|scalar| {
                (
                    *scalar,
                    Character {
                        scalar: *scalar,
                        name: None,
                        aliases: Vec::new(),
                    },
                )
            })
            .collect();
        for line in records(&self.names) {
            cancelled(cancel)?;
            let row = NameRow::parse(line)?;
            for (scalar, character) in rows.range_mut(
                Scalar::from_u32(row.first).expect("valid")
                    ..=Scalar::from_u32(row.last).expect("valid"),
            ) {
                character.name = Some(row.name(scalar.0 as u32).into_owned());
            }
        }
        for line in records(&self.aliases) {
            cancelled(cancel)?;
            let row = AliasRow::parse(line)?;
            if let Some(character) = rows.get_mut(&row.scalar) {
                character.aliases.push(Alias {
                    name: row.name.into(),
                    kind: row.kind,
                });
            }
        }
        Ok(rows.into_values().collect())
    }
}

fn keep(found: &mut BTreeSet<u32>, value: u32) {
    found.insert(value);
    if found.len() > PAGE_SIZE + 1 {
        found.pop_last();
    }
}

// The shared search folds the query once. UCD names are uppercase ASCII, so
// compare their spans without allocating a folded string for every scalar.
fn matches_name(query: &search::Query, name: &str) -> bool {
    matches_spans(query, name.as_bytes(), &[])
}

fn matches_spans(query: &search::Query, prefix: &[u8], suffix: &[u8]) -> bool {
    query.words().iter().all(|word| {
        let spans = prefix.iter().chain(suffix.iter()).copied();
        contains_ascii(word.as_bytes(), spans.clone())
            || contains_ascii(word.as_bytes(), spans.filter(|b| *b != b'-'))
    })
}

fn contains_ascii(needle: &[u8], mut haystack: impl Iterator<Item = u8> + Clone) -> bool {
    while let Some(first) = haystack.next() {
        if first.eq_ignore_ascii_case(&needle[0]) {
            let mut rest = haystack.clone();
            if needle[1..]
                .iter()
                .all(|b| rest.next().is_some_and(|c| c.eq_ignore_ascii_case(b)))
            {
                return true;
            }
        }
    }
    false
}

fn unpack(bytes: &[u8], length: usize, sha: &str) -> Result<String, Error> {
    let bytes = deflate::gunzip(bytes, length).map_err(Error::Data)?;
    if bytes.len() != length
        || Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
            != sha
    {
        return bad("The bundled Unicode data does not match its pinned version.");
    }
    String::from_utf8(bytes).map_err(|_| Error::Data("The Unicode data is not UTF-8.".into()))
}

fn records(source: &str) -> impl Iterator<Item = &str> {
    source
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| !line.is_empty())
}
fn bad<T>(reason: &str) -> Result<T, Error> {
    Err(Error::Data(reason.into()))
}
fn hex(code: &str) -> Result<Scalar, Error> {
    if !(4..=6).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
        return bad("Invalid Unicode scalar.");
    }
    u32::from_str_radix(code, 16)
        .ok()
        .and_then(Scalar::from_u32)
        .ok_or_else(|| Error::Data("Invalid Unicode scalar.".into()))
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ' || b == b'-')
}

struct NameRow<'a> {
    first: u32,
    last: u32,
    pattern: &'a str,
}
impl<'a> NameRow<'a> {
    fn parse(line: &'a str) -> Result<Self, Error> {
        let mut fields = line.split(';').map(str::trim);
        let (Some(code), Some(pattern), None) = (fields.next(), fields.next(), fields.next())
        else {
            return bad("A Unicode name row has the wrong fields.");
        };
        let (first, last) = code.split_once("..").unwrap_or((code, code));
        let first = hex(first)?.0 as u32;
        let last = hex(last)?.0 as u32;
        let base = pattern.strip_suffix('*').unwrap_or(pattern);
        if first > last
            || (first <= 0xDFFF && last >= 0xD800)
            || !valid_name(base)
            || base.contains('*')
            || (first != last && !pattern.ends_with('*'))
        {
            return bad("A Unicode name range or pattern is invalid.");
        }
        Ok(Self {
            first,
            last,
            pattern,
        })
    }
    fn matches(&self, query: &search::Query, value: u32) -> bool {
        let Some(prefix) = self.pattern.strip_suffix('*') else {
            return matches_name(query, self.pattern);
        };
        if matches_name(query, prefix) {
            return true;
        }
        let mut digits = [b'0'; 6];
        let width = if value <= 0xFFFF {
            4
        } else if value <= 0xFFFFF {
            5
        } else {
            6
        };
        let mut remainder = value;
        for byte in digits[..width].iter_mut().rev() {
            *byte = b"0123456789ABCDEF"[(remainder & 0xF) as usize];
            remainder >>= 4;
        }
        matches_spans(query, prefix.as_bytes(), &digits[..width])
    }

    fn name(&self, value: u32) -> std::borrow::Cow<'a, str> {
        match self.pattern.strip_suffix('*') {
            Some(prefix) => format!("{prefix}{value:04X}").into(),
            None => self.pattern.into(),
        }
    }
}
struct AliasRow<'a> {
    scalar: Scalar,
    name: &'a str,
    kind: AliasKind,
}
impl<'a> AliasRow<'a> {
    fn parse(line: &'a str) -> Result<Self, Error> {
        let mut fields = line.split(';').map(str::trim);
        let (Some(code), Some(name), Some(kind), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return bad("A Unicode alias row is invalid.");
        };
        if !valid_name(name) {
            return bad("A Unicode alias name is invalid.");
        }
        let kind = match kind.to_ascii_lowercase().as_str() {
            "correction" => AliasKind::Correction,
            "control" => AliasKind::Control,
            "alternate" => AliasKind::Alternate,
            "figment" => AliasKind::Figment,
            "abbreviation" => AliasKind::Abbreviation,
            _ => return bad("A Unicode alias has an unknown type."),
        };
        Ok(Self {
            scalar: hex(code)?,
            name,
            kind,
        })
    }
}
