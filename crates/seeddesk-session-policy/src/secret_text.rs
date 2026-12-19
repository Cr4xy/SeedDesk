//! Text typed into a password field, kept in memory no core dump contains.
//!
//! A core limit of zero does not stop every collector: the kernel ignores the
//! limit when `core_pattern` pipes cores to a program, and the collector then
//! decides for itself. A page marked `MADV_DONTDUMP` is left out of the core
//! by the kernel itself, whatever collects it; the core's
//! `authentication::no_dump` makes such pages. A [`SecretText`] is one such
//! page holding at most [`MAX_SESSION_SECRET_BYTES`] of UTF-8. It never grows,
//! so typing leaves no earlier copy behind in a released allocation, and
//! everything it held is zeroed before it shortens, clears or goes away.
//!
//! The page is not locked into memory: swap remains the host's policy.

use std::{fmt, io, ptr::NonNull};

use seeddesk_core::{
    authentication::{
        no_dump::{map_no_dump_pages, wipe_and_unmap},
        zero_bytes,
    },
    desktop_protocol::MAX_SESSION_SECRET_BYTES,
};

/// Up to [`MAX_SESSION_SECRET_BYTES`] of text in one private page that the
/// kernel leaves out of every core dump of this process.
pub struct SecretText {
    page: NonNull<u8>,
    page_size: usize,
    len: usize,
}

// SAFETY: the page is mapped by and owned exclusively by this value; nothing
// else holds its address, so moving the owner to another thread moves sole
// access with it.
unsafe impl Send for SecretText {}

impl SecretText {
    /// Maps a fresh, empty page and excludes it from core dumps. Fails rather
    /// than ever holding the text in ordinary memory.
    pub fn new() -> io::Result<Self> {
        let (page, page_size) = map_no_dump_pages(MAX_SESSION_SECRET_BYTES)?;
        Ok(Self {
            page,
            page_size,
            len: 0,
        })
    }

    pub fn as_str(&self) -> &str {
        // SAFETY: the first `len` bytes of the mapping are initialized and only
        // ever written by `push`/`push_str` from whole characters, and `pop`
        // shortens at a character boundary.
        unsafe {
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.page.as_ptr(), self.len))
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn char_count(&self) -> usize {
        self.as_str().chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends one character. Refuses a control character or one that would
    /// take the text past [`MAX_SESSION_SECRET_BYTES`].
    pub fn push(&mut self, character: char) -> bool {
        let mut encoded = [0; 4];
        let accepted = self.push_str(character.encode_utf8(&mut encoded));
        zero_bytes(&mut encoded);
        accepted
    }

    /// Appends all of `text` or, when any of it is a control character or the
    /// whole would not fit, none of it.
    pub fn push_str(&mut self, text: &str) -> bool {
        if text.chars().any(char::is_control)
            || self.len.saturating_add(text.len()) > MAX_SESSION_SECRET_BYTES
        {
            return false;
        }
        let (start, end) = (self.len, self.len + text.len());
        self.capacity_mut()[start..end].copy_from_slice(text.as_bytes());
        self.len = end;
        true
    }

    /// Removes the last character, zeroing its bytes first. Answers whether
    /// there was one.
    pub fn pop(&mut self) -> bool {
        let Some((start, _)) = self.as_str().char_indices().next_back() else {
            return false;
        };
        let end = self.len;
        zero_bytes(&mut self.capacity_mut()[start..end]);
        self.len = start;
        true
    }

    pub fn clear(&mut self) {
        let end = self.len;
        zero_bytes(&mut self.capacity_mut()[..end]);
        self.len = 0;
    }

    fn capacity_mut(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is at least `MAX_SESSION_SECRET_BYTES` long,
        // readable and writable, zero-filled by the kernel, and borrowed
        // exclusively through `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.page.as_ptr(), MAX_SESSION_SECRET_BYTES) }
    }

    #[cfg(test)]
    fn capacity(&self) -> &[u8] {
        // SAFETY: as in `capacity_mut`, borrowed shared through `&self`.
        unsafe { std::slice::from_raw_parts(self.page.as_ptr(), MAX_SESSION_SECRET_BYTES) }
    }
}

impl Drop for SecretText {
    fn drop(&mut self) {
        // SAFETY: the mapping `map_no_dump_pages` made in `new`, owned by this
        // value alone; no borrow of it can outlive `self`, and `len` never
        // exceeds `MAX_SESSION_SECRET_BYTES`, which the mapping covers.
        unsafe { wipe_and_unmap(self.page, self.page_size, self.len) };
    }
}

impl fmt::Debug for SecretText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_core::authentication::excluded_from_core_dumps;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_lives_in_a_page_left_out_of_core_dumps() {
        let mut text = SecretText::new().unwrap();
        assert!(text.push_str("fixture-typed-answer"));
        assert!(excluded_from_core_dumps(text.as_str().as_ptr()));
        let ordinary = String::from("fixture-typed-answer");
        assert!(
            !excluded_from_core_dumps(ordinary.as_ptr()),
            "the lookup tells the two kinds of memory apart"
        );
    }

    #[test]
    fn removing_text_leaves_only_zeroes_behind() {
        let mut text = SecretText::new().unwrap();
        assert!(text.push_str("aé"));
        assert!(text.push('z'));
        assert!(text.pop());
        assert_eq!(text.as_str(), "aé");
        assert!(text.capacity()[text.len()..].iter().all(|&byte| byte == 0));
        assert!(text.pop());
        assert_eq!(text.as_str(), "a");
        assert!(text.capacity()[1..].iter().all(|&byte| byte == 0));
        assert!(text.push_str("bcd"));
        text.clear();
        assert!(text.is_empty());
        assert!(text.capacity().iter().all(|&byte| byte == 0));
        assert!(!text.pop());
    }

    #[test]
    fn edits_are_bounded_whole_and_free_of_control_characters() {
        let mut text = SecretText::new().unwrap();
        assert!(!text.push('\n'));
        assert!(!text.push_str("ab\tc"));
        assert!(text.is_empty());
        assert!(text.push_str(&"a".repeat(MAX_SESSION_SECRET_BYTES - 1)));
        assert!(!text.push('é'), "a character that does not fit is refused");
        assert!(
            !text.push_str("bc"),
            "text that does not fit is refused whole"
        );
        assert!(text.push('b'));
        assert_eq!(text.len(), MAX_SESSION_SECRET_BYTES);
        assert_eq!(text.char_count(), MAX_SESSION_SECRET_BYTES);
        assert!(!text.push('c'));
        assert_eq!(format!("{text:?}"), "[redacted]");
    }
}
