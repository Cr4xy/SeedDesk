use super::*;
use anyhow::{ensure, Result};
use std::cell::RefCell;

const ASCII_CHUNK: usize = 64 * 1024;

/// Linear, non-overlapping character-folded matching with original byte
/// offsets. The working set depends on the query, never the message length.
pub struct Matcher<'a> {
    needle: &'a [char],
    failure: Vec<usize>,
    ascii: Option<String>,
    scratch: RefCell<String>,
}

impl<'a> Matcher<'a> {
    pub fn new(needle: &'a [char]) -> Self {
        let mut failure = vec![0; needle.len()];
        for index in 1..needle.len() {
            let mut prefix = failure[index - 1];
            while prefix > 0 && needle[index] != needle[prefix] {
                prefix = failure[prefix - 1];
            }
            if needle[index] == needle[prefix] {
                prefix += 1;
            }
            failure[index] = prefix;
        }
        Self {
            needle,
            failure,
            ascii: (!needle.is_empty() && needle.iter().all(char::is_ascii))
                .then(|| needle.iter().collect()),
            scratch: RefCell::new(String::new()),
        }
    }

    pub(super) fn scan(&self) -> Scan<'_> {
        Scan {
            matcher: self,
            prefix: 0,
            offset: 0,
            characters: 0,
            starts: vec![0; self.needle.len()],
            count: 0,
            first: None,
            last_end: 0,
            #[cfg(test)]
            scalar_only: false,
            pending: Vec::with_capacity(4),
        }
    }

    pub fn matches(&mut self, text: &str) -> (usize, Option<Range<usize>>) {
        if text.len() <= ASCII_CHUNK && !text.contains('K') {
            if let Some(needle) = &self.ascii {
                let scratch = self.lowercase(text);
                return ascii_matches(&scratch, needle, 0);
            }
        }
        let mut scan = self.scan();
        scan.feed(text.as_bytes()).expect("message text is UTF-8");
        scan.finish().expect("message text is complete UTF-8")
    }

    fn lowercase(&self, text: &str) -> std::cell::RefMut<'_, String> {
        let mut scratch = self.scratch.borrow_mut();
        scratch.clear();
        if scratch.capacity() < text.len() {
            scratch.reserve_exact(text.len());
        }
        scratch.push_str(text);
        scratch.make_ascii_lowercase();
        scratch
    }

    // The earlier scalar implementation, retained only for the opt-in
    // before/after diagnostic. It follows the same feed/UTF-8 path as before.
    #[cfg(test)]
    pub(super) fn matches_scalar(&self, text: &str) -> (usize, Option<Range<usize>>) {
        let mut scan = self.scan();
        scan.scalar_only = true;
        scan.feed(text.as_bytes()).expect("message text is UTF-8");
        scan.finish().expect("message text is complete UTF-8")
    }
}

fn ascii_matches(text: &str, needle: &str, mut from: usize) -> (usize, Option<Range<usize>>) {
    let mut count = 0;
    let mut first = None;
    while let Some(at) = text[from..].find(needle) {
        let start = from + at;
        from = start + needle.len();
        count += 1;
        first.get_or_insert(start..from);
    }
    (count, first)
}

pub(super) struct Scan<'a> {
    matcher: &'a Matcher<'a>,
    prefix: usize,
    offset: usize,
    characters: usize,
    starts: Vec<usize>,
    count: usize,
    first: Option<Range<usize>>,
    last_end: usize,
    #[cfg(test)]
    scalar_only: bool,
    pending: Vec<u8>,
}

impl Scan<'_> {
    fn text(&mut self, mut text: &str) {
        #[cfg(test)]
        if self.scalar_only {
            self.scalar(text);
            return;
        }
        while !text.is_empty() {
            let mut end = text.len().min(ASCII_CHUNK);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let part = &text[..end];
            if self.matcher.ascii.is_some()
                && self.matcher.needle.len() <= part.len()
                && !part.contains('K')
            {
                self.ascii(part);
            } else {
                self.scalar(part);
            }
            text = &text[end..];
        }
    }

    fn ascii(&mut self, text: &str) {
        let base = self.offset;
        let width = self.matcher.needle.len() - 1;
        if self.prefix > 0 {
            // Only this prefix can complete a match that began in the prior
            // chunk. It has fewer characters than the query, so cannot count
            // an independent in-chunk match twice.
            let end = text
                .char_indices()
                .nth(width)
                .map_or(text.len(), |(at, _)| at);
            self.scalar(&text[..end]);
        }
        let from = self.last_end.saturating_sub(base);
        let mut last = from;
        {
            let scratch = self.matcher.lowercase(text);
            let needle = self.matcher.ascii.as_ref().unwrap();
            while let Some(at) = scratch[last..].find(needle) {
                let start = last + at;
                last = start + needle.len();
                self.first.get_or_insert(base + start..base + last);
                self.last_end = base + last;
                self.count = self.count.saturating_add(1);
            }
        }
        // Only Kelvin folds non-ASCII into an ASCII query; chunks with it take the scalar path.
        let suffix = text[last..]
            .char_indices()
            .rev()
            .nth(width.saturating_sub(1))
            .map_or(last, |(at, _)| last + at);
        let suffix = if width == 0 { text.len() } else { suffix };
        self.prefix = 0;
        self.characters = 0;
        self.offset = base + suffix;
        self.scalar(&text[suffix..]);
    }

    fn scalar(&mut self, text: &str) {
        let needle = self.matcher.needle;
        if needle.is_empty() {
            self.offset += text.len();
            return;
        }
        for (at, character) in text.char_indices() {
            self.starts[self.characters % needle.len()] = self.offset + at;
            self.characters += 1;
            let character = folded(character);
            while self.prefix > 0 && needle[self.prefix] != character {
                self.prefix = self.matcher.failure[self.prefix - 1];
            }
            if needle[self.prefix] == character {
                self.prefix += 1;
            }
            if self.prefix == needle.len() {
                let start = self.starts[(self.characters - needle.len()) % needle.len()];
                // Folding preserves the number of characters, including
                // Kelvin, and may change their UTF-8 width.
                let end = self.offset + at + text[at..].chars().next().unwrap().len_utf8();
                self.first.get_or_insert(start..end);
                self.last_end = end;
                self.count = self.count.saturating_add(1);
                self.prefix = 0;
            }
        }
        self.offset += text.len();
    }

    pub(super) fn feed(&mut self, mut bytes: &[u8]) -> Result<()> {
        while !self.pending.is_empty() && !bytes.is_empty() {
            self.pending.push(bytes[0]);
            bytes = &bytes[1..];
            if let Ok(text) = std::str::from_utf8(&self.pending) {
                let mut utf8 = [0; 4];
                let length = text.len();
                utf8[..length].copy_from_slice(text.as_bytes());
                self.pending.clear();
                self.text(std::str::from_utf8(&utf8[..length])?);
            } else {
                ensure!(self.pending.len() < 4, "invalid UTF-8 in search storage");
            }
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => self.text(text),
            Err(error) => {
                ensure!(
                    error.error_len().is_none(),
                    "invalid UTF-8 in search storage"
                );
                self.text(std::str::from_utf8(&bytes[..error.valid_up_to()])?);
                self.pending
                    .extend_from_slice(&bytes[error.valid_up_to()..]);
            }
        }
        Ok(())
    }

    pub(super) fn finish(self) -> Result<(usize, Option<Range<usize>>)> {
        ensure!(
            self.pending.is_empty(),
            "incomplete UTF-8 in search storage"
        );
        Ok((self.count, self.first))
    }
}

pub(super) fn marks(text: &str, needle: &[char]) -> Vec<Range<usize>> {
    let mut result = Vec::new();
    let mut from = 0;
    while let Some(range) = find_folded(text, from, needle) {
        from = range.end;
        result.push(range);
    }
    result
}

pub(super) struct HitBuilder {
    hit: ChatSearchHit,
    hours: BTreeMap<u32, u32>,
    written: u64,
}

impl HitBuilder {
    pub(super) fn new(identity: &str, messages: usize, written: u64) -> Self {
        Self {
            hit: ChatSearchHit {
                identity: identity.to_owned(),
                messages,
                matches: 0,
                matched_messages: 0,
                latest_unix_ms: 0,
                strip: Vec::new(),
                snippets: Vec::new(),
                hours: Vec::new(),
            },
            hours: BTreeMap::new(),
            written,
        }
    }

    pub(super) fn wants_snippet(&self, at: Option<u64>, window: Option<&Range<u64>>) -> bool {
        self.hit.snippets.len() < CHAT_SEARCH_SNIPPETS
            && window.is_none_or(|window| window.contains(&at.unwrap_or(self.written)))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn message(
        &mut self,
        ordinal: usize,
        speaker: Speaker,
        model: Option<AgentModel>,
        at: Option<u64>,
        count: usize,
        first: Option<Range<usize>>,
        quote: Option<(String, Vec<Range<usize>>)>,
        original: bool,
        window: Option<&Range<u64>>,
    ) {
        if let Some(at) = at {
            self.written = at;
        }
        let Some(first) = first else {
            return;
        };
        let hour = u32::try_from(self.written / 3_600_000).unwrap_or(u32::MAX);
        let count32 = u32::try_from(count).unwrap_or(u32::MAX);
        let slot = self.hours.entry(hour).or_default();
        *slot = slot.saturating_add(count32);
        if window.is_some_and(|window| !window.contains(&self.written)) {
            return;
        }
        self.hit.matches = self.hit.matches.saturating_add(count);
        self.hit.matched_messages += 1;
        self.hit.latest_unix_ms = self.hit.latest_unix_ms.max(self.written);
        if self.hit.strip.is_empty() {
            self.hit.strip = vec![StripBin::default(); CHAT_SEARCH_STRIP_BINS];
        }
        let slot = &mut self.hit.strip[strip_bin(ordinal, self.hit.messages)];
        slot.matches = slot.matches.saturating_add(count32);
        slot.first.get_or_insert(ordinal);
        if let Some((text, marks)) = quote {
            self.hit.snippets.push(ChatSearchSnippet {
                ordinal,
                byte: if original { first.start } else { 0 },
                speaker,
                model,
                at_unix_ms: self.written,
                text,
                marks,
                matches: count,
            });
        }
    }

    pub(super) fn finish(mut self) -> Option<ChatSearchHit> {
        self.hit.hours = self.hours.into_iter().collect();
        (!self.hit.hours.is_empty()).then_some(self.hit)
    }
}
