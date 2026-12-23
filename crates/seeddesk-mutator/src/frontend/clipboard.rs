use super::*;

/// The first clipboard text form both sides know, preferring MIME declarations
/// over X11 selection atoms.
pub(crate) fn preferred_text_mime(offered: &[String]) -> Option<&'static str> {
    CLIPBOARD_TEXT_MIME_TYPES
        .iter()
        .copied()
        .find(|wanted| offered.iter().any(|mime| mime == wanted))
}

pub(crate) fn preferred_image_kind(offered: &[String]) -> Option<&'static ClipboardImageKind> {
    CLIPBOARD_IMAGE_KINDS
        .iter()
        .find(|kind| offered.iter().any(|mime| mime == kind.mime_type))
}

/// Chooses paste form by `offered` order, which SeedDesk's broker preserves with primary source
/// formats ahead of derived conversions (so editor text+renderings stay text, screenshots stay
/// images, and derived-text opt-in formats are ignored).
pub(crate) fn preferred_paste_form(offered: &[String]) -> Option<PasteForm> {
    for mime in offered {
        if CLIPBOARD_TEXT_MIME_TYPES.contains(&mime.as_str()) {
            return preferred_text_mime(offered).map(PasteForm::Text);
        }
        if CLIPBOARD_IMAGE_KINDS
            .iter()
            .any(|kind| kind.mime_type == mime)
        {
            return preferred_image_kind(offered).map(PasteForm::Image);
        }
    }
    None
}

/// What a clipboard offer holds, named in one bounded line. Enough to tell an
/// image from a document in a notice or in the journal, and never enough for
/// whatever a foreign client advertises to flood either.
pub(crate) fn offered_mime_summary(offered: &[String]) -> String {
    if offered.is_empty() {
        return "nothing".to_owned();
    }
    offered
        .iter()
        .take(4)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(160)
        .collect()
}

pub(crate) fn read_clipboard_content(pipe: ReadPipe, form: PasteForm) -> io::Result<PastedContent> {
    match form {
        PasteForm::Text(_) => {
            let text = read_clipboard_pipe(pipe)?;
            // Normalize controls on this worker too. Ordinary text and LF
            // lines keep their original allocation.
            let cleaned = match crate::try_sanitize_clipboard_text(&text, true).map_err(|_| {
                io::Error::other("Not enough memory to paste this text. Your draft is unchanged.")
            })? {
                std::borrow::Cow::Owned(cleaned) => cleaned,
                std::borrow::Cow::Borrowed(_) => text,
            };
            Ok(PastedContent::Text(cleaned))
        }
        // Decode and normalize images on the clipboard reader thread rather than blocking the UI
        // window thread waiting to draw the paste.
        PasteForm::Image(kind) => {
            read_clipboard_image(pipe).map(|bytes| prepare_pasted_picture(kind, bytes))
        }
    }
}

/// Re-encodes oversized PNGs for drawing without feeding malformed bytes to the media decoder;
/// leaves safe PNGs byte-for-byte intact and falls back to file-path attachments for other formats
/// or conversion failures.
pub(crate) fn prepare_pasted_picture(
    kind: &'static ClipboardImageKind,
    bytes: Vec<u8>,
) -> PastedContent {
    if let Ok(drawn) = picture_thumbnail(kind, &bytes) {
        return PastedContent::Image {
            kind,
            bytes,
            drawn: Some(drawn),
        };
    }
    if kind.mime_type == "image/png" && bytes.starts_with(kind.signature) {
        if let Ok(converted) = convert_chat_picture_to_png(&bytes) {
            let png = &CLIPBOARD_IMAGE_KINDS[0];
            if let Ok(drawn) = picture_thumbnail(png, &converted) {
                return PastedContent::Image {
                    kind: png,
                    bytes: converted,
                    drawn: Some(drawn),
                };
            }
        }
    }
    PastedContent::Image {
        kind,
        bytes,
        drawn: None,
    }
}

/// Read every byte of the offered text on the clipboard reader's thread.
/// Valid UTF-8 reuses the read allocation; invalid runs are replaced exactly
/// as before, with fallible growth rather than an allocator abort.
pub(crate) fn read_clipboard_pipe(pipe: ReadPipe) -> io::Result<String> {
    clipboard_text_from_bytes(read_content_bytes(clipboard_pipe_file(pipe))?)
}

pub(super) fn clipboard_text_from_bytes(bytes: Vec<u8>) -> io::Result<String> {
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error) => {
            let bytes = error.into_bytes();
            let mut rest = bytes.as_slice();
            let mut text = String::new();
            while !rest.is_empty() {
                let (valid, invalid) = match std::str::from_utf8(rest) {
                    Ok(_) => (rest.len(), 0),
                    Err(error) => (
                        error.valid_up_to(),
                        error
                            .error_len()
                            .unwrap_or(rest.len() - error.valid_up_to()),
                    ),
                };
                text.try_reserve(valid.saturating_add(usize::from(invalid > 0) * 3))
                    .map_err(|_| io::Error::other("There is not enough memory to paste this text. Your draft is unchanged."))?;
                text.push_str(std::str::from_utf8(&rest[..valid]).expect("validated UTF-8 prefix"));
                if invalid > 0 {
                    text.push('\u{fffd}');
                }
                rest = &rest[valid + invalid..];
            }
            Ok(text)
        }
    }
}

pub(crate) fn copy_clipboard_bytes(source: &[u8]) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(source.len()).map_err(|_| {
        io::Error::other(
            "There is not enough memory to paste this picture. Your draft is unchanged.",
        )
    })?;
    bytes.extend_from_slice(source);
    Ok(bytes)
}

/// Reads a whole `text/uri-list` drop: every file it names, in the order it names them.
pub(crate) fn read_dropped_file_uris(pipe: ReadPipe) -> io::Result<Vec<PathBuf>> {
    let mut file = clipboard_pipe_file(pipe);
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_FILE_DROP_URI_LIST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_DROP_URI_LIST_BYTES {
        return Err(io::Error::other("the dropped URI list is too large"));
    }
    parse_dropped_file_uri_list(&bytes)
}

/// Blank and comment lines are allowed. One line that names no local file refuses the whole drop,
/// so nothing a person dropped is left out without a word.
pub(crate) fn parse_dropped_file_uri_list(bytes: &[u8]) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for line in bytes.split(|byte| *byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        files.push(local_file_uri_path(line)?);
    }
    if files.is_empty() {
        return Err(io::Error::other("the drop did not name a file"));
    }
    Ok(files)
}

pub(super) fn local_file_uri_path(uri: &[u8]) -> io::Result<PathBuf> {
    let Some(colon) = uri.iter().position(|byte| *byte == b':') else {
        return Err(io::Error::other("the drop did not contain a file URI"));
    };
    if !uri[..colon].eq_ignore_ascii_case(b"file") {
        return Err(io::Error::other("only a local file can be attached"));
    }
    let mut path = &uri[colon + 1..];
    if let Some(authority_and_path) = path.strip_prefix(b"//") {
        let Some(slash) = authority_and_path.iter().position(|byte| *byte == b'/') else {
            return Err(io::Error::other("the file URI has no absolute path"));
        };
        let authority = &authority_and_path[..slash];
        if !authority.is_empty() && !authority.eq_ignore_ascii_case(b"localhost") {
            return Err(io::Error::other("only a local file can be attached"));
        }
        path = &authority_and_path[slash..];
    }
    if !path.starts_with(b"/") {
        return Err(io::Error::other("the file URI has no absolute path"));
    }
    if path.contains(&0) {
        return Err(io::Error::other("the file URI contains a zero byte"));
    }
    if path.iter().any(|byte| matches!(*byte, b'?' | b'#')) {
        return Err(io::Error::other(
            "the file URI contains a query or fragment",
        ));
    }
    let mut decoded = Vec::new();
    decoded
        .try_reserve(path.len())
        .map_err(|error| io::Error::other(format!("could not reserve the file path: {error}")))?;
    let mut index = 0;
    while index < path.len() {
        if path[index] != b'%' {
            decoded.push(path[index]);
            index += 1;
            continue;
        }
        let Some(encoded) = path.get(index + 1..index + 3) else {
            return Err(io::Error::other("the file URI has an incomplete escape"));
        };
        let Some(high) = uri_hex_digit(encoded[0]) else {
            return Err(io::Error::other("the file URI has an invalid escape"));
        };
        let Some(low) = uri_hex_digit(encoded[1]) else {
            return Err(io::Error::other("the file URI has an invalid escape"));
        };
        let byte = high << 4 | low;
        if byte == 0 {
            return Err(io::Error::other("the file URI contains a zero byte"));
        }
        decoded.push(byte);
        index += 3;
    }
    let path = PathBuf::from(OsString::from_vec(decoded));
    if !path.is_absolute() {
        return Err(io::Error::other("the file URI has no absolute path"));
    }
    Ok(path)
}

pub(super) fn uri_hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Read the complete picture on its reader thread, without a byte ceiling.
pub(crate) fn read_clipboard_image(pipe: ReadPipe) -> io::Result<Vec<u8>> {
    read_content_bytes(clipboard_pipe_file(pipe))
}

/// Move via OwnedFd instead of ReadPipe::IntoRawFd, which drops the File under calloop and causes
/// EBADF.
pub(crate) fn clipboard_pipe_file(pipe: ReadPipe) -> File {
    File::from(OwnedFd::from(pipe))
}

/// Formats `named` (a drawn picture's rich mark or a file/undrawn-picture path) padded with spaces
/// against the text outside the selection that the paste replaces.
pub(crate) fn try_attachment_message_text(input: &Editor, named: &str) -> Result<String> {
    let replaced = input
        .selection()
        .unwrap_or_else(|| input.caret()..input.caret());
    let before = &input.text()[..replaced.start];
    let after = &input.text()[replaced.end..];
    let mut text = String::new();
    text.try_reserve(named.len().saturating_add(2))
        .context("reserve attachment draft text")?;
    if before.ends_with(|character: char| !character.is_whitespace()) {
        text.push(' ');
    }
    text.push_str(named);
    if !after.starts_with(char::is_whitespace) {
        text.push(' ');
    }
    Ok(text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PastedReference {
    /// The chat of this window whose private worktree the word is, as the
    /// resolver counts them.
    Chat(usize),
    /// The harness-wishlist entry the word refers to, as the resolver counts
    /// the entries it read for this one paste.
    Wishlist(usize),
}

/// Parsed run of pasted text: exact chat worktree paths (the external identifier shown in
/// headers/agents/terminals) and harness-wishlist tokens become rich reference marks; everything
/// else stays verbatim text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PastedRun<'a> {
    Text(&'a str),
    Reference {
        /// The word as it was pasted, which is what the run falls back to
        /// when the draft has no mark left to stand its reference at.
        word: &'a str,
        reference: PastedReference,
    },
}

/// Surrounding punctuation/markdown delimiters and trailing `/` stripped before matching; safe
/// because the trimmed candidate must still match a chat's exact worktree path.
const PASTED_PATH_OPENING: [char; 6] = ['`', '"', '\'', '(', '[', '<'];
const PASTED_PATH_CLOSING: [char; 11] = ['`', '"', '\'', ')', ']', '>', ',', '.', ';', ':', '/'];

/// Splits `text` into `PastedRun`s, offering only whole-word candidates to `resolve` so paths to
/// files inside a worktree stay plain text rather than becoming chat references.
pub(crate) fn split_pasted_references<'a>(
    text: &'a str,
    mut resolve: impl FnMut(&str) -> Option<PastedReference>,
) -> Vec<PastedRun<'a>> {
    let mut runs = Vec::new();
    let mut written = 0;
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let start = index + (rest.len() - rest.trim_start().len());
        let Some(from_word) = text.get(start..).filter(|rest| !rest.is_empty()) else {
            break;
        };
        let end = start
            + from_word
                .find(char::is_whitespace)
                .unwrap_or(from_word.len());
        index = end;
        let span = pasted_path_span(&text[start..end]);
        let (path_start, path_end) = (start + span.start, start + span.end);
        if path_start >= path_end {
            continue;
        }
        let word = &text[path_start..path_end];
        let Some(reference) = resolve(word) else {
            continue;
        };
        if written < path_start {
            runs.push(PastedRun::Text(&text[written..path_start]));
        }
        runs.push(PastedRun::Reference { word, reference });
        written = path_end;
    }
    if written < text.len() {
        runs.push(PastedRun::Text(&text[written..]));
    }
    runs
}

fn pasted_path_span(word: &str) -> Range<usize> {
    let opened = word.trim_start_matches(|character| PASTED_PATH_OPENING.contains(&character));
    let start = word.len() - opened.len();
    let path = opened.trim_end_matches(|character| PASTED_PATH_CLOSING.contains(&character));
    start..start + path.len()
}

/// One paste that carries references, with the wishlist entries its
/// references were resolved against: everything the draft needs to stand its
/// rich items without reading the wishlist again.
#[derive(Debug)]
pub(crate) struct PastedDraftReferences {
    pub(crate) text: String,
    pub(crate) links: Vec<(char, PastedReference)>,
    pub(crate) entries: Vec<DraftWishlistReference>,
}

/// One paste that carries references: the text the message field takes, and
/// what stands at the marks written into it, in the order they were written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PastedReferences {
    pub(crate) text: String,
    pub(crate) links: Vec<(char, PastedReference)>,
}

/// Renders `runs` using `mark` placeholders; runs left when `mark` returns `None` fall back to the
/// original pasted word, matching attachment mark exhaustion.
pub(crate) fn composed_pasted_draft(
    runs: &[PastedRun<'_>],
    mut mark: impl FnMut() -> Option<char>,
) -> Result<PastedReferences> {
    let linked = runs
        .iter()
        .filter(|run| matches!(run, PastedRun::Reference { .. }))
        .count();
    let bytes = runs.iter().fold(0, |bytes: usize, run| {
        bytes.saturating_add(match run {
            PastedRun::Text(text) => text.len(),
            PastedRun::Reference { word, .. } => word.len(),
        })
    });
    let mut text = String::new();
    text.try_reserve(bytes.saturating_add(linked.saturating_mul(char::MAX.len_utf8())))
        .context("reserve pasted draft text")?;
    let mut links = Vec::new();
    links
        .try_reserve_exact(linked)
        .context("reserve pasted chat links")?;
    for run in runs {
        match run {
            PastedRun::Text(written) => text.push_str(written),
            PastedRun::Reference { word, reference } => match mark() {
                Some(mark) => {
                    text.push(mark);
                    links.push((mark, *reference));
                }
                None => text.push_str(word),
            },
        }
    }
    Ok(PastedReferences { text, links })
}

pub(crate) fn editor_bytes_after_replacement(editor: &Editor, inserted: usize) -> usize {
    editor
        .text()
        .len()
        .saturating_sub(editor.selection().map_or(0, |selection| selection.len()))
        .saturating_add(inserted)
}

pub(crate) fn bounded_settings_path_text(text: &str, replace_controls: bool) -> Result<String> {
    let mut cleaned = String::new();
    cleaned
        .try_reserve(text.len().min(MAX_AGENT_READ_ONLY_MOUNT_BYTES))
        .context("reserve bounded settings path")?;
    for character in text.chars() {
        let character = if character.is_control() {
            if !replace_controls {
                continue;
            }
            ' '
        } else {
            character
        };
        if cleaned.len().saturating_add(character.len_utf8()) > MAX_AGENT_READ_ONLY_MOUNT_BYTES {
            bail!("the settings path is too long");
        }
        cleaned.push(character);
    }
    Ok(cleaned)
}

/// Only the referenced snapshots survive this one worker read.
#[derive(Default)]
pub(crate) struct PreparedWishlist {
    pub(crate) entries: Vec<DraftWishlistReference>,
    pub(crate) warning: Option<String>,
}
pub(super) fn wishlist_snapshot(entry: &crate::harness_wishlist::Entry) -> DraftWishlistReference {
    DraftWishlistReference {
        id: entry.id.clone(),
        title: chat_title_text(&entry.title),
        context: entry.reference_context(),
    }
}
pub(super) fn legacy_wishlist_ids(text: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    split_pasted_references(text, |word| {
        if let Some(id) = crate::harness_wishlist::referenced_id(word) {
            ids.insert(id.to_owned());
        }
        None
    });
    ids
}
pub(super) fn prepare_wishlist_references(
    text: &str,
    read: impl FnOnce() -> Result<Vec<crate::harness_wishlist::Entry>>,
) -> PreparedWishlist {
    let ids = legacy_wishlist_ids(text);
    if ids.is_empty() {
        return PreparedWishlist::default();
    }
    match read() {
        Ok(entries) => PreparedWishlist { entries:entries.into_iter().filter(|entry| ids.contains(&entry.id))
            .map(|entry| wishlist_snapshot(&entry)).collect(), warning:None },
        Err(error) => PreparedWishlist { entries:Vec::new(), warning:Some(format!("The Harness wishlist could not be read, so its references were pasted as text: {error:#}")) },
    }
}
impl Mutator {
    pub(super) fn prepare_own_wishlist_paste(
        &mut self,
        identity: &str,
        destination: PasteDestination,
        text: Arc<String>,
    ) {
        let chat_identity = identity.to_owned();
        let shared = self.chat_store.shared_state_directory.clone();
        self.spawn_clipboard_paste(identity, move || {
            let wishlist = prepare_wishlist_references(&text, || {
                crate::harness_wishlist::WishlistStore::read_entries(&shared)
            });
            ClipboardPaste {
                destination,
                chat_identity,
                wishlist: Some(wishlist),
                content: Ok(PastedContent::Text((*text).clone())),
            }
        });
    }

    fn spawn_clipboard_paste(
        &mut self,
        identity: &str,
        prepare: impl FnOnce() -> ClipboardPaste + Send + 'static,
    ) {
        if !self.reserve_pending_paste(identity) {
            return;
        }
        let sender = self.workers.paste_sender.clone();
        let spawned = thread::Builder::new()
            .name("mutator-clipboard-reader".to_owned())
            .spawn(move || {
                let _ = sender.send(prepare());
            });
        if let Err(error) = spawned {
            self.pending_pastes.remove(identity);
            self.notice = Some(Notice::navigation_detail(
                "notice.could_not_start_the_clipboard_reader_c49eb7",
                format!("{error}"),
            ));
            self.frames.invalidate();
        }
    }
}

// A private foreign payload has an honest bound before serde allocates. A
// single copied entry can expand up to six bytes per JSON-escaped byte.
pub(super) const RICH_WISHLIST_MIME: &str = "application/x-seeddesk-wishlist-snapshot+json";
const MAX_RICH_WISHLIST_BYTES: usize =
    crate::harness_wishlist::MAX_REFERENCE_CONTEXT_BYTES * 6 + 4096;
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WishlistClipboard {
    version: u8,
    snapshot: DraftWishlistReference,
}
pub(super) fn decode_wishlist_clipboard(bytes: &[u8]) -> io::Result<(String, PreparedWishlist)> {
    if bytes.len() > MAX_RICH_WISHLIST_BYTES {
        return Err(io::Error::other(
            "The copied wishlist snapshot is too large.",
        ));
    }
    let document: WishlistClipboard = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    let snapshot = document.snapshot;
    if document.version != 1
        || crate::harness_wishlist::referenced_id(&format!(
            "{}{}",
            crate::harness_wishlist::REFERENCE_PREFIX,
            snapshot.id
        ))
        .is_none()
        || snapshot.title != chat_title_text(&snapshot.title)
        || snapshot.context.is_empty()
        || snapshot.context.len() > crate::harness_wishlist::MAX_REFERENCE_CONTEXT_BYTES
    {
        return Err(io::Error::other(
            "The copied wishlist snapshot is invalid or uses an unsupported version.",
        ));
    }
    Ok((
        format!(
            "{}{}",
            crate::harness_wishlist::REFERENCE_PREFIX,
            snapshot.id
        ),
        PreparedWishlist {
            entries: vec![snapshot],
            warning: None,
        },
    ))
}
pub(super) fn preferred_draft_paste_form(offered: &[String]) -> Option<PasteForm> {
    for mime in offered {
        if mime == RICH_WISHLIST_MIME || CLIPBOARD_TEXT_MIME_TYPES.contains(&mime.as_str()) {
            return if offered.iter().any(|mime| mime == RICH_WISHLIST_MIME) {
                Some(PasteForm::Text(RICH_WISHLIST_MIME))
            } else {
                preferred_text_mime(offered).map(PasteForm::Text)
            };
        }
        if CLIPBOARD_IMAGE_KINDS
            .iter()
            .any(|kind| kind.mime_type == mime)
        {
            return preferred_image_kind(offered).map(PasteForm::Image);
        }
    }
    None
}
pub(super) fn read_rich_wishlist_clipboard(
    pipe: ReadPipe,
) -> io::Result<(String, PreparedWishlist)> {
    let mut bytes = Vec::new();
    Read::by_ref(&mut clipboard_pipe_file(pipe))
        .take(MAX_RICH_WISHLIST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    decode_wishlist_clipboard(&bytes)
}
impl Mutator {
    pub(super) fn copy_wishlist_snapshot(&mut self, entry: crate::harness_wishlist::Entry) {
        let text = Arc::new(entry.reference());
        match serde_json::to_vec(&WishlistClipboard {
            version: 1,
            snapshot: wishlist_snapshot(&entry),
        }) {
            Ok(bytes) => {
                self.set_clipboard_source(ClipboardSource::Wishlist {
                    text,
                    bytes: Arc::new(bytes),
                });
            }
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_copy_the_wishlist_entry_72a2ed",
                    format!("{error}"),
                ));
                self.frames.invalidate();
            }
        }
    }
    pub(super) fn paste_own_wishlist_snapshot(
        &mut self,
        identity: &str,
        destination: PasteDestination,
        bytes: Arc<Vec<u8>>,
    ) {
        let chat_identity = identity.to_owned();
        self.spawn_clipboard_paste(identity, move || match decode_wishlist_clipboard(&bytes) {
            Ok((text, wishlist)) => ClipboardPaste {
                destination,
                chat_identity,
                wishlist: Some(wishlist),
                content: Ok(PastedContent::Text(text)),
            },
            Err(error) => ClipboardPaste {
                destination,
                chat_identity,
                wishlist: None,
                content: Err(error),
            },
        });
    }
}
