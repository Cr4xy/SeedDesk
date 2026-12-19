//! File drag/drop/clipboard exchange without reading file bytes (recipients open paths with their
//! own permissions); drags offer text/uri-list plus file:// URIs in plain text so browsers open
//! rather than search.
//! Drops and pastes reject plain text so text naming a file is never treated as a file;
//! try_/_CONTENT APIs handle unbounded lists with checked allocation vs MAX_FILE_LIST_BYTES.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::clipboard::{OutOfMemory, Received, Want, MAX_FILE_LIST_BYTES};

use crate::file_clipboard::Clip;

/// The list of files, one URI per line, as RFC 2483 spells it.
pub const URI_LIST: &str = "text/uri-list";
pub const UTF8_TEXT: &str = "text/plain;charset=utf-8";
/// The same again under the name a program written before UTF-8 asks for.
pub const PLAIN_TEXT: &str = "text/plain";

#[derive(Debug)]
pub enum PathTextError {
    NotText(PathBuf),
    OutOfMemory,
}

/// Rejects non-UTF-8 or control characters (newlines break one-path-per-line; tabs/escapes act as
/// terminal commands).
pub fn try_path_text(paths: &[PathBuf]) -> Result<String, PathTextError> {
    let mut text = String::new();
    for path in paths {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        let line = absolute
            .to_str()
            .filter(|line| !line.chars().any(char::is_control))
            .ok_or_else(|| PathTextError::NotText(absolute.clone()))?;
        text.try_reserve(
            line.len()
                .checked_add(1)
                .ok_or(PathTextError::OutOfMemory)?,
        )
        .map_err(|_| PathTextError::OutOfMemory)?;
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
    }
    Ok(text)
}

/// Everything a drag out of this window offers, best first. The order is what
/// a target that takes the first thing it recognizes gets.
pub const MIME_TYPES: [&str; 3] = [URI_LIST, UTF8_TEXT, PLAIN_TEXT];

/// Accepted drop MIME types (text/uri-list only). Plain text is intentionally excluded so dragged
/// text that names a file is never copied or moved as a file.
pub const DROPPED_FILES_MIME_TYPES: [&str; 1] = [URI_LIST];

/// Copied or cut files as GNOME Files, Nemo, Caja, Thunar and PCManFM put them
/// on the clipboard: `copy` or `cut` on the first line, then one URI per line.
/// Its first line says whether pasting moves the files.
pub const COPIED_FILES: &str = "x-special/gnome-copied-files";

/// KDE file managers pair this one-byte intent with the same URI list.
pub const KDE_CUT_SELECTION: &str = "application/x-kde-cutselection";
pub const CLIPBOARD_MIME_TYPES: [&str; 5] = [
    COPIED_FILES,
    URI_LIST,
    KDE_CUT_SELECTION,
    UTF8_TEXT,
    PLAIN_TEXT,
];

/// Companion forms read from the same selection as [`PASTED_FILES`].
/// The marker is one byte; every other complete value decodes as Copy.
pub const PASTED_FILES_COMPANIONS: &[Want] = &[
    Want::unbounded(&[KDE_CUT_SELECTION]),
    Want::new(&[URI_LIST], MAX_FILE_LIST_BYTES),
];

/// [`PASTED_FILES_COMPANIONS`] for [`PASTED_FILES_CONTENT`]: the list beside
/// the marker is content as long as the one it confirms.
pub const PASTED_FILES_CONTENT_COMPANIONS: &[Want] = &[
    Want::unbounded(&[KDE_CUT_SELECTION]),
    Want::content(&[URI_LIST]),
];

/// What pasting into the file list reads, best first. Plain text is not among
/// them: text that happens to name a file is still text, and pasting it into
/// the list must not copy the file it names.
pub const PASTED_FILES_MIME_TYPES: [&str; 2] = [COPIED_FILES, URI_LIST];

pub const PASTED_FILES: Want = Want::new(&PASTED_FILES_MIME_TYPES, MAX_FILE_LIST_BYTES);

pub const PASTED_FILES_CONTENT: Want = Want::content(&PASTED_FILES_MIME_TYPES);

pub const FILE_LIST: Want = Want::new(&DROPPED_FILES_MIME_TYPES, MAX_FILE_LIST_BYTES);

pub const FILE_LIST_CONTENT: Want = Want::content(&DROPPED_FILES_MIME_TYPES);

pub fn clipboard_payloads(clip: &Clip) -> Vec<(&'static str, Vec<u8>)> {
    try_clipboard_payloads(clip).expect("memory for a copied list of files")
}

pub fn try_clipboard_payloads(clip: &Clip) -> Result<Vec<(&'static str, Vec<u8>)>, OutOfMemory> {
    let mut payloads = Vec::new();
    payloads
        .try_reserve_exact(CLIPBOARD_MIME_TYPES.len())
        .map_err(|_| OutOfMemory)?;
    for mime in CLIPBOARD_MIME_TYPES {
        if let Some(bytes) = try_clipboard_payload(clip, mime)? {
            payloads.push((mime, bytes));
        }
    }
    Ok(payloads)
}

pub fn clipboard_payload(clip: &Clip, mime: &str) -> Option<Vec<u8>> {
    try_clipboard_payload(clip, mime).expect("memory for a copied list of files")
}

pub fn try_clipboard_payload(clip: &Clip, mime: &str) -> Result<Option<Vec<u8>>, OutOfMemory> {
    Ok(Some(match mime {
        COPIED_FILES => {
            let first: &[u8] = if clip.cut { b"cut" } else { b"copy" };
            try_uri_lines(&clip.paths, first, b"\n", b"")?
        }
        KDE_CUT_SELECTION => {
            let mut marker = Vec::new();
            marker.try_reserve_exact(1).map_err(|_| OutOfMemory)?;
            marker.push(if clip.cut { b'1' } else { b'0' });
            marker
        }
        URI_LIST => try_uri_lines(&clip.paths, b"", b"", b"\r\n")?,
        UTF8_TEXT | PLAIN_TEXT => try_uri_lines(&clip.paths, b"", b"\n", b"")?,
        _ => return Ok(None),
    }))
}

/// `first`, then one URI for each path, each with `before` ahead of it —
/// except the very first thing written — and `after` behind it, in one
/// allocation of exactly the size it needs.
fn try_uri_lines(
    paths: &[PathBuf],
    first: &[u8],
    before: &[u8],
    after: &[u8],
) -> Result<Vec<u8>, OutOfMemory> {
    let lead = |index: usize| {
        if index == 0 && first.is_empty() {
            &b""[..]
        } else {
            before
        }
    };
    let mut length = first.len();
    for (index, path) in paths.iter().enumerate() {
        length = uri_length(path)
            .and_then(|uri| uri.checked_add(lead(index).len()))
            .and_then(|line| line.checked_add(after.len()))
            .and_then(|line| length.checked_add(line))
            .ok_or(OutOfMemory)?;
    }
    let mut list = Vec::new();
    list.try_reserve_exact(length).map_err(|_| OutOfMemory)?;
    list.extend_from_slice(first);
    for (index, path) in paths.iter().enumerate() {
        list.extend_from_slice(lead(index));
        push_file_uri(&mut list, path);
        list.extend_from_slice(after);
    }
    Ok(list)
}

/// Parses a clipboard file payload, returning None if mime is not in PASTED_FILES_MIME_TYPES. Only
/// an explicit cut header produces a move; a plain URI list has no ownership intent so it always
/// copies.
pub fn pasted_files(mime: &str, bytes: &[u8]) -> Option<Clip> {
    try_pasted_files(mime, bytes).expect("memory for the paths of a pasted list of files")
}

pub fn try_pasted_files(mime: &str, bytes: &[u8]) -> Result<Option<Clip>, OutOfMemory> {
    Ok(Some(match mime {
        COPIED_FILES => {
            let (first, rest) = match bytes.iter().position(|byte| *byte == b'\n') {
                Some(at) => (&bytes[..at], &bytes[at + 1..]),
                None => (bytes, &[][..]),
            };
            // A first line that is neither word is read as part of the list,
            // where anything that is not a file is skipped anyway.
            match trim(first) {
                b"cut" => Clip {
                    paths: try_paths_in_uri_list(rest)?,
                    cut: true,
                },
                b"copy" => Clip {
                    paths: try_paths_in_uri_list(rest)?,
                    cut: false,
                },
                _ => Clip {
                    paths: try_paths_in_uri_list(bytes)?,
                    cut: false,
                },
            }
        }
        URI_LIST => Clip {
            paths: try_paths_in_uri_list(bytes)?,
            cut: false,
        },
        _ => return Ok(None),
    }))
}

/// Decodes file intent from one source-fenced companion read (bounded by MAX_FILE_LIST_BYTES; use
/// try_pasted_files_with for PASTED_FILES_CONTENT).
/// KDE_CUT_SELECTION must come from the same offer (never a cached selection), and conflicting or
/// malformed metadata defaults to Copy.
pub fn pasted_files_received(received: &Received) -> Option<Clip> {
    paired_files(
        received.format,
        &received.bytes,
        received.companion(KDE_CUT_SELECTION),
        received.companion(URI_LIST),
    )
}

/// Fallible version of pasted_files_received using kde (KDE_CUT_SELECTION) and uri (URI_LIST) from
/// the same selection offer.
/// Conflicting or malformed metadata defaults to Copy; returns None if mime is not in
/// PASTED_FILES_MIME_TYPES.
pub fn try_pasted_files_with(
    mime: &str,
    bytes: &[u8],
    kde: Option<&[u8]>,
    uri: Option<&[u8]>,
) -> Result<Option<Clip>, OutOfMemory> {
    let Some(mut clip) = try_pasted_files(mime, bytes)? else {
        return Ok(None);
    };
    let Some(marker) = kde else {
        return Ok(Some(clip));
    };
    let intent = match marker {
        b"1" => true,
        b"0" => false,
        _ => {
            clip.cut = false;
            return Ok(Some(clip));
        }
    };
    if mime == COPIED_FILES {
        let first = bytes
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        let gnome = match trim(first) {
            b"cut" => Some(true),
            b"copy" => Some(false),
            _ => None,
        };
        clip.cut = gnome == Some(intent)
            && intent
            && match uri {
                Some(uri) => try_paths_in_uri_list(uri)? == clip.paths,
                None => false,
            };
    } else {
        clip.cut = intent;
    }
    Ok(Some(clip))
}

fn paired_files(mime: &str, bytes: &[u8], kde: Option<&[u8]>, uri: Option<&[u8]>) -> Option<Clip> {
    try_pasted_files_with(mime, bytes, kde, uri)
        .expect("memory for the paths of a pasted list of files")
}

/// Active file drag selection; keeps the grabbed entry E whole alongside paths so the pointer drag
/// mark reuses the row's already-rendered file appearance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drag<E> {
    /// The entry the drag took hold of, used for the mark under the pointer.
    pub entry: E,
    paths: Vec<PathBuf>,
}

impl<E: FileEntry> Drag<E> {
    /// Carry the worker's complete selected paths, including the held entry.
    pub fn of_paths(entry: E, paths: Vec<PathBuf>) -> Self {
        Self { entry, paths }
    }

    pub fn of(entry: E) -> Self {
        let paths = vec![entry.path().to_owned()];
        Self { entry, paths }
    }

    pub fn of_many(entry: E, entries: Vec<E>) -> Self {
        let mut paths: Vec<PathBuf> = entries.into_iter().map(|entry| entry.into_path()).collect();
        if !paths.iter().any(|path| path == entry.path()) {
            paths.insert(0, entry.path().to_owned());
        }
        Self { entry, paths }
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn payload(&self, mime: &str) -> Option<Vec<u8>> {
        match mime {
            URI_LIST => Some(uri_list(self.paths()).into_bytes()),
            UTF8_TEXT | PLAIN_TEXT => Some(as_text(self.paths()).into_bytes()),
            _ => None,
        }
    }

    pub fn try_payloads(&self) -> Result<Vec<(&'static str, Vec<u8>)>, OutOfMemory> {
        let mut payloads = Vec::new();
        payloads
            .try_reserve_exact(MIME_TYPES.len())
            .map_err(|_| OutOfMemory)?;
        for format in MIME_TYPES {
            let bytes = match format {
                URI_LIST => try_uri_lines(self.paths(), b"", b"", b"\r\n")?,
                UTF8_TEXT | PLAIN_TEXT => try_uri_lines(self.paths(), b"", b"\n", b"")?,
                _ => unreachable!("declared file drag format"),
            };
            payloads.push((format, bytes));
        }
        Ok(payloads)
    }
}

/// RFC 3986 unreserved byte predicate; paths are arbitrary non-UTF-8 bytes, so all other bytes are
/// %XX-encoded and decoded byte-for-byte.
const fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// Formats path as a local file:// URI with empty authority (host omitted) and '/' preserved; all
/// other non-unreserved bytes (including spaces) are percent-encoded.
pub fn file_uri(path: &Path) -> String {
    let mut uri = Vec::with_capacity(uri_length(path).unwrap_or_default());
    push_file_uri(&mut uri, path);
    String::from_utf8(uri).expect("a file URI is ASCII")
}

fn uri_length(path: &Path) -> Option<usize> {
    path.as_os_str()
        .as_bytes()
        .iter()
        .try_fold(FILE_SCHEME.len(), |length, byte| {
            length.checked_add(if *byte == b'/' || unreserved(*byte) {
                1
            } else {
                3
            })
        })
}

fn push_file_uri(out: &mut Vec<u8>, path: &Path) {
    out.extend_from_slice(FILE_SCHEME);
    for byte in path.as_os_str().as_bytes() {
        if *byte == b'/' || unreserved(*byte) {
            out.push(*byte);
        } else {
            out.extend_from_slice(&[
                b'%',
                HEX[usize::from(byte >> 4)],
                HEX[usize::from(byte & 0xf)],
            ]);
        }
    }
}

const FILE_SCHEME: &[u8] = b"file://";

const HEX: [u8; 16] = *b"0123456789ABCDEF";

/// Parses local paths from a text/uri-list (RFC 2483 # comments ignored), preserving non-UTF-8
/// percent-decoded bytes.
/// Rejects remote hosts, non-file/non-absolute entries, and paths containing NUL bytes.
pub fn paths_in_uri_list(list: &[u8]) -> Vec<PathBuf> {
    try_paths_in_uri_list(list).expect("memory for the paths of a list of files")
}

pub fn try_paths_in_uri_list(list: &[u8]) -> Result<Vec<PathBuf>, OutOfMemory> {
    let mut paths = Vec::new();
    for line in list.split(|byte| *byte == b'\n') {
        let line = trim(line);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if let Some(rest) = line.strip_prefix(b"file://") {
            // Everything up to the first separator is the authority. Empty
            // and `localhost` both mean this machine; any other name is a
            // file this window cannot reach as a path.
            let Some(at) = rest.iter().position(|byte| *byte == b'/') else {
                continue;
            };
            let host = &rest[..at];
            if !host.is_empty() && !host.eq_ignore_ascii_case(b"localhost") {
                continue;
            }
            let name = try_unescape(&rest[at..])?;
            if !name.contains(&0) {
                try_push(&mut paths, PathBuf::from(OsString::from_vec(name)))?;
            }
        } else if line.starts_with(b"/") && !line.contains(&0) {
            try_push(
                &mut paths,
                PathBuf::from(OsString::from_vec(try_copy(line)?)),
            )?;
        }
    }
    Ok(paths)
}

/// Strict local-path parser for Move adoption; rejects the whole payload on any remote URI or
/// malformed entry.
pub fn all_paths_in_uri_list(list: &[u8]) -> Option<Vec<PathBuf>> {
    try_all_paths_in_uri_list(list).expect("memory for the paths of a dropped list of files")
}

pub fn try_all_paths_in_uri_list(list: &[u8]) -> Result<Option<Vec<PathBuf>>, OutOfMemory> {
    let mut paths = Vec::new();
    for line in list.split(|byte| *byte == b'\n').map(trim) {
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let path = if let Some(rest) = line.strip_prefix(b"file://") {
            let Some(at) = rest.iter().position(|byte| *byte == b'/') else {
                return Ok(None);
            };
            let host = &rest[..at];
            if !host.is_empty() && !host.eq_ignore_ascii_case(b"localhost") {
                return Ok(None);
            }
            let escaped = &rest[at..];
            if !well_escaped(escaped) {
                return Ok(None);
            }
            try_unescape(escaped)?
        } else if line.starts_with(b"/") {
            try_copy(line)?
        } else {
            return Ok(None);
        };
        if path.contains(&0) {
            return Ok(None);
        }
        try_push(&mut paths, PathBuf::from(OsString::from_vec(path)))?;
    }
    Ok(Some(paths))
}

/// Whether every escape in one URI path is whole, and nothing in it is a
/// control, a space, or a query or fragment where a file's name should be.
fn well_escaped(escaped: &[u8]) -> bool {
    let mut at = 0;
    while at < escaped.len() {
        if escaped[at] == b'%' {
            let whole = escaped.get(at + 1).and_then(hex_digit).is_some()
                && escaped.get(at + 2).and_then(hex_digit).is_some();
            if !whole {
                return false;
            }
            at += 3;
        } else {
            if escaped[at].is_ascii_control() || matches!(escaped[at], b'?' | b'#' | b' ') {
                return false;
            }
            at += 1;
        }
    }
    true
}

fn try_push<T>(list: &mut Vec<T>, item: T) -> Result<(), OutOfMemory> {
    list.try_reserve(1).map_err(|_| OutOfMemory)?;
    list.push(item);
    Ok(())
}

fn try_copy(bytes: &[u8]) -> Result<Vec<u8>, OutOfMemory> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| OutOfMemory)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

/// One line without the spacing a writer may have put round it. A carriage
/// return is spacing here: RFC 2483 ends every line with one.
fn trim(line: &[u8]) -> &[u8] {
    let mut line = line;
    while let [first, rest @ ..] = line {
        if !first.is_ascii_whitespace() {
            break;
        }
        line = rest;
    }
    while let [rest @ .., last] = line {
        if !last.is_ascii_whitespace() {
            break;
        }
        line = rest;
    }
    line
}

/// One percent-escaped URI path as the bytes it stands for. They are never
/// more than the escaped text, so its length is all that is reserved.
fn try_unescape(text: &[u8]) -> Result<Vec<u8>, OutOfMemory> {
    let mut out = Vec::new();
    out.try_reserve_exact(text.len()).map_err(|_| OutOfMemory)?;
    let mut at = 0;
    while at < text.len() {
        if let (b'%', Some(high), Some(low)) = (
            text[at],
            text.get(at + 1).and_then(hex_digit),
            text.get(at + 2).and_then(hex_digit),
        ) {
            out.push(high * 16 + low);
            at += 3;
            continue;
        }
        out.push(text[at]);
        at += 1;
    }
    Ok(out)
}

fn hex_digit(byte: &u8) -> Option<u8> {
    char::from(*byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

/// The paths as a `text/uri-list` document: one URI per line, each line ended
/// rather than separated, exactly as RFC 2483 states it.
pub fn uri_list(paths: &[PathBuf]) -> String {
    let list = try_uri_lines(paths, b"", b"", b"\r\n").expect("memory for a list of files");
    String::from_utf8(list).expect("a list of file URIs is ASCII")
}

/// The same URIs for a target that asked for text: separated by newlines, with
/// nothing after the last one, because a text field is not a document.
pub fn as_text(paths: &[PathBuf]) -> String {
    let text = try_uri_lines(paths, b"", b"\n", b"").expect("memory for a list of files");
    String::from_utf8(text).expect("a list of file URIs is ASCII")
}

pub trait FileEntry {
    fn path(&self) -> &Path;
    fn into_path(self) -> PathBuf;
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    use super::{
        as_text, clipboard_payload, clipboard_payloads, file_uri, pasted_files, paths_in_uri_list,
        uri_list, Drag, CLIPBOARD_MIME_TYPES, COPIED_FILES, FILE_LIST, FILE_LIST_CONTENT,
        MIME_TYPES, PASTED_FILES, PASTED_FILES_CONTENT, PASTED_FILES_MIME_TYPES, PLAIN_TEXT,
        URI_LIST, UTF8_TEXT,
    };
    use crate::file_clipboard::Clip;
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Entry {
        path: PathBuf,
    }
    impl super::FileEntry for Entry {
        fn path(&self) -> &std::path::Path {
            &self.path
        }
        fn into_path(self) -> PathBuf {
            self.path
        }
    }

    fn entry(path: &str) -> Entry {
        Entry {
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn an_ordinary_path_crosses_as_itself() {
        assert_eq!(
            file_uri(&PathBuf::from("/home/somebody/notes.txt")),
            "file:///home/somebody/notes.txt"
        );
    }

    #[test]
    fn everything_a_reader_could_misread_is_percent_encoded() {
        assert_eq!(
            file_uri(&PathBuf::from("/tmp/holiday photos/#1 & 2?.png")),
            "file:///tmp/holiday%20photos/%231%20%26%202%3F.png"
        );
        // A name is bytes, not text: one that is not UTF-8 at all still names
        // a real file and still has to cross.
        let raw = PathBuf::from(OsString::from_vec(vec![b'/', b't', 0xff, 0x80]));
        assert_eq!(file_uri(&raw), "file:///t%FF%80");
    }

    #[test]
    fn a_uri_list_ends_every_line_and_text_ends_none() {
        let paths = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        assert_eq!(uri_list(&paths), "file:///a\r\nfile:///b\r\n");
        assert_eq!(as_text(&paths), "file:///a\nfile:///b");
        assert_eq!(uri_list(&[]), "");
    }

    #[test]
    fn a_drag_answers_every_type_it_offered_and_nothing_else() {
        let drag = Drag::of(entry("/home/somebody/report.pdf"));
        assert_eq!(drag.paths(), [PathBuf::from("/home/somebody/report.pdf")]);
        assert_eq!(
            drag.payload(URI_LIST).as_deref(),
            Some(b"file:///home/somebody/report.pdf\r\n".as_slice())
        );
        assert_eq!(
            drag.payload(UTF8_TEXT).as_deref(),
            Some(b"file:///home/somebody/report.pdf".as_slice())
        );
        assert_eq!(drag.payload(PLAIN_TEXT), drag.payload(UTF8_TEXT));
        assert_eq!(drag.payload("image/png"), None);
        assert_eq!(drag.payload("text/uri-list "), None);
    }

    #[test]
    fn every_path_written_out_comes_back_as_itself() {
        let paths = vec![
            PathBuf::from("/home/somebody/notes.txt"),
            PathBuf::from("/tmp/holiday photos/#1 & 2?.png"),
            PathBuf::from(OsString::from_vec(vec![b'/', b't', 0xff, 0x80])),
        ];
        assert_eq!(paths_in_uri_list(uri_list(&paths).as_bytes()), paths);
    }

    #[test]
    fn a_dropped_list_takes_this_machines_files_and_leaves_the_rest() {
        let list = concat!(
            "# a comment, which RFC 2483 says to skip\r\n",
            "file:///home/somebody/one\r\n",
            "file://localhost/home/somebody/two\r\n",
            "file://another-machine/elsewhere\r\n",
            "https://example.invalid/not-a-file\r\n",
            "  /tmp/three  \r\n",
            "\r\n",
        );
        assert_eq!(
            paths_in_uri_list(list.as_bytes()),
            [
                PathBuf::from("/home/somebody/one"),
                PathBuf::from("/home/somebody/two"),
                PathBuf::from("/tmp/three"),
            ]
        );
        assert!(paths_in_uri_list(b"").is_empty());
    }

    #[test]
    fn a_name_no_file_can_have_is_left_out() {
        assert_eq!(
            paths_in_uri_list(b"file:///tmp/bad%00name\nfile:///tmp/good\n/tmp/raw\0nul\n"),
            [PathBuf::from("/tmp/good")]
        );
    }

    #[test]
    fn a_half_written_escape_stays_the_bytes_it_already_was() {
        assert_eq!(
            paths_in_uri_list(b"file:///tmp/100%\n"),
            [PathBuf::from("/tmp/100%")]
        );
        assert_eq!(
            paths_in_uri_list(b"file:///tmp/%zz%2fname\n"),
            [PathBuf::from("/tmp/%zz/name")]
        );
    }

    #[test]
    fn copied_files_say_whether_the_paste_moves_them() {
        let paths = vec![
            PathBuf::from("/home/somebody/a file"),
            PathBuf::from("/home/somebody/Pictures"),
        ];
        let copy = Clip {
            paths: paths.clone(),
            cut: false,
        };
        let cut = Clip {
            paths: paths.clone(),
            cut: true,
        };
        assert_eq!(
            clipboard_payload(&copy, COPIED_FILES).as_deref(),
            Some(
                b"copy\nfile:///home/somebody/a%20file\nfile:///home/somebody/Pictures".as_slice()
            )
        );
        assert_eq!(
            clipboard_payload(&cut, COPIED_FILES).as_deref(),
            Some(b"cut\nfile:///home/somebody/a%20file\nfile:///home/somebody/Pictures".as_slice())
        );
        assert_eq!(
            clipboard_payload(&cut, URI_LIST),
            Some(uri_list(&paths).into_bytes())
        );
        assert_eq!(
            clipboard_payload(&cut, UTF8_TEXT),
            Some(as_text(&paths).into_bytes())
        );
        assert_eq!(clipboard_payload(&cut, "image/png"), None);
        for mime in CLIPBOARD_MIME_TYPES {
            assert!(clipboard_payload(&copy, mime).is_some(), "{mime}");
        }
        let offered = clipboard_payloads(&cut);
        assert_eq!(
            offered.iter().map(|(mime, _)| *mime).collect::<Vec<_>>(),
            CLIPBOARD_MIME_TYPES,
            "a copy is offered in every spelling, best first"
        );
        for (mime, bytes) in offered {
            assert_eq!(Some(bytes), clipboard_payload(&cut, mime), "{mime}");
        }
    }

    #[test]
    fn a_paste_and_a_drop_read_only_what_says_it_is_files() {
        let offered = |names: &[&str]| {
            names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        };
        let text = offered(&[UTF8_TEXT, PLAIN_TEXT]);
        assert_eq!(PASTED_FILES.choose(&text), None);
        assert_eq!(FILE_LIST.choose(&text), None);
        assert_eq!(FILE_LIST_CONTENT.choose(&text), None);
        let copied = offered(&[UTF8_TEXT, URI_LIST, COPIED_FILES]);
        assert_eq!(PASTED_FILES.choose(&copied), Some(COPIED_FILES));
        assert_eq!(FILE_LIST.choose(&copied), Some(URI_LIST));
        assert_eq!(FILE_LIST_CONTENT.choose(&copied), Some(URI_LIST));
        // A drag out of a file browser still lands on another one.
        assert_eq!(FILE_LIST.choose(&offered(&MIME_TYPES)), Some(URI_LIST));
    }

    #[test]
    fn every_copied_or_cut_list_comes_back_as_itself() {
        let paths = vec![
            PathBuf::from("/tmp/holiday photos/#1 & 2?.png"),
            PathBuf::from(OsString::from_vec(vec![b'/', b't', 0xff, 0x80])),
        ];
        for cut in [false, true] {
            let clip = Clip {
                paths: paths.clone(),
                cut,
            };
            for mime in PASTED_FILES_MIME_TYPES {
                let payload = clipboard_payload(&clip, mime).expect("offered");
                let read = pasted_files(mime, &payload).expect("understood");
                assert_eq!(read.paths, paths, "{mime}");
                assert_eq!(read.cut, cut && mime == COPIED_FILES, "{mime}");
            }
        }
    }

    #[test]
    fn a_pasted_list_is_read_the_way_other_file_managers_write_it() {
        assert_eq!(
            pasted_files(COPIED_FILES, b"cut\r\nfile:///a\r\nfile:///b\r\n"),
            Some(Clip {
                paths: vec![PathBuf::from("/a"), PathBuf::from("/b")],
                cut: true,
            })
        );
        assert_eq!(
            pasted_files(COPIED_FILES, b"file:///a\n"),
            Some(Clip {
                paths: vec![PathBuf::from("/a")],
                cut: false,
            }),
            "a list without its first word is a copy"
        );
        assert_eq!(
            pasted_files(COPIED_FILES, b"cut"),
            Some(Clip {
                paths: Vec::new(),
                cut: true,
            })
        );
        assert_eq!(
            pasted_files(URI_LIST, b"file:///a\r\n"),
            Some(Clip {
                paths: vec![PathBuf::from("/a")],
                cut: false,
            })
        );
        assert_eq!(
            pasted_files(UTF8_TEXT, b"/a"),
            None,
            "text naming a file is not a file"
        );
    }

    #[test]
    fn a_multiple_selection_crosses_as_one_uri_per_selected_path() {
        let first = entry("/home/somebody/one");
        let drag = Drag::of_many(
            first.clone(),
            vec![first, entry("/home/somebody/two"), entry("/tmp/three")],
        );
        assert_eq!(drag.len(), 3);
        assert_eq!(
            drag.payload(URI_LIST).as_deref(),
            Some(
                b"file:///home/somebody/one\r\nfile:///home/somebody/two\r\nfile:///tmp/three\r\n"
                    .as_slice()
            )
        );
    }
    #[test]
    fn kde_marker_and_gnome_intent_agree_only_on_the_same_file_list() {
        use super::{paired_files, KDE_CUT_SELECTION};
        let uri = b"file:///a\r\n";
        assert!(paired_files(URI_LIST, uri, Some(b"1"), None).unwrap().cut);
        for marker in [b"0".as_slice(), b"?", b"1\n", b""] {
            assert!(!paired_files(URI_LIST, uri, Some(marker), None).unwrap().cut);
        }
        assert!(
            paired_files(COPIED_FILES, b"cut\nfile:///a", Some(b"1"), Some(uri))
                .unwrap()
                .cut
        );
        for (gnome, marker, list) in [
            (
                b"copy\nfile:///a".as_slice(),
                b"1".as_slice(),
                Some(uri.as_slice()),
            ),
            (b"cut\nfile:///a", b"0", Some(uri.as_slice())),
            (b"cut\nfile:///a", b"1", Some(b"file:///b".as_slice())),
            (b"cut\nfile:///a", b"1", None),
            (b"file:///a", b"1", Some(uri.as_slice())),
        ] {
            assert!(
                !paired_files(COPIED_FILES, gnome, Some(marker), list)
                    .unwrap()
                    .cut
            );
        }
        for cut in [false, true] {
            let clip = Clip {
                paths: vec![PathBuf::from("/a")],
                cut,
            };
            assert_eq!(
                clipboard_payload(&clip, KDE_CUT_SELECTION),
                Some(vec![if cut { b'1' } else { b'0' }])
            );
        }
    }
    #[test]
    fn a_move_adopts_every_path_or_refuses_the_entire_uri_payload() {
        use super::all_paths_in_uri_list;
        assert_eq!(
            all_paths_in_uri_list(b"# comment\r\nfile:///a%20b\r\n/tmp/c\n"),
            Some(vec![PathBuf::from("/a b"), PathBuf::from("/tmp/c")])
        );
        for bad in [
            b"file://remote/a".as_slice(),
            b"not-a-file",
            b"file:///bad%",
            b"file:///bad%zz",
            b"file:///bad%00name",
            b"file:///a?query",
            b"file:///a#fragment",
        ] {
            let mut mixed = b"file:///valid\n".to_vec();
            mixed.extend_from_slice(bad);
            assert_eq!(all_paths_in_uri_list(&mixed), None);
        }
    }

    #[test]
    fn a_list_longer_than_any_old_bound_is_read_whole_in_every_spelling() {
        use super::{
            try_all_paths_in_uri_list, try_clipboard_payloads, try_pasted_files_with,
            KDE_CUT_SELECTION,
        };
        use crate::clipboard::MAX_FILE_LIST_BYTES;
        let paths: Vec<PathBuf> = (0..20_000)
            .map(|index| {
                PathBuf::from(OsString::from_vec(
                    format!("/home/somebody/Pictures/holiday {index:05} été.png").into_bytes(),
                ))
            })
            .chain([PathBuf::from(OsString::from_vec(vec![
                b'/', b't', 0xff, 0x80,
            ]))])
            .collect();
        assert!(PASTED_FILES.is_bounded() && !PASTED_FILES.is_content());
        assert!(FILE_LIST.is_bounded() && !FILE_LIST.is_content());
        assert!(!PASTED_FILES_CONTENT.is_bounded() && PASTED_FILES_CONTENT.is_content());
        assert!(!FILE_LIST_CONTENT.is_bounded() && FILE_LIST_CONTENT.is_content());
        for cut in [false, true] {
            let clip = Clip {
                paths: paths.clone(),
                cut,
            };
            let payloads = try_clipboard_payloads(&clip).unwrap();
            assert_eq!(payloads, clipboard_payloads(&clip));
            let payload = |mime: &str| {
                payloads
                    .iter()
                    .find(|(offered, _)| *offered == mime)
                    .map(|(_, bytes)| bytes.as_slice())
                    .unwrap()
            };
            assert!(payload(URI_LIST).len() > MAX_FILE_LIST_BYTES);
            let copied = try_pasted_files_with(
                COPIED_FILES,
                payload(COPIED_FILES),
                Some(payload(KDE_CUT_SELECTION)),
                Some(payload(URI_LIST)),
            )
            .unwrap()
            .unwrap();
            assert_eq!(copied.paths, paths);
            assert_eq!(copied.cut, cut, "the marker and the list agree");
            let listed = try_pasted_files_with(URI_LIST, payload(URI_LIST), None, None)
                .unwrap()
                .unwrap();
            assert_eq!(listed.paths, paths);
            assert!(!listed.cut, "a plain list is a copy");
            assert_eq!(
                try_all_paths_in_uri_list(payload(URI_LIST)).unwrap(),
                Some(paths.clone())
            );
            assert_eq!(
                try_all_paths_in_uri_list(payload(UTF8_TEXT)).unwrap(),
                Some(paths.clone())
            );
            assert_eq!(
                try_pasted_files_with(UTF8_TEXT, payload(UTF8_TEXT), None, None).unwrap(),
                None,
                "text naming files is still not files"
            );
        }
    }
}
