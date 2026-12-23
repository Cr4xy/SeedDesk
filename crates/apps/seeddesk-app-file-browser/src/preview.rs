//! What one file looks like, small enough to draw beside its name.
//!
//! Two kinds of preview are worth making and both are made away from the
//! window, because either can take longer than a frame.
//!
//! - **A picture.** A photograph, a drawing, or the first frame of a film,
//!   made small in its own shape. A picture in any format the apps' shared reader
//!   reads — PNG, JPEG, GIF, BMP, ICO and WebP ([`crate::picture`]) — is
//!   decoded here, with nothing started beside it. A film, and a picture in a
//!   format behind decoders no file explorer should carry — HEIF, AVIF, TIFF,
//!   H.264, VP9, AV1 — is converted by `ffmpeg` at [`CONVERTER`], which every
//!   SeedDesk machine has because the desktop's screen recording requires it
//!   before SeedDesk starts. It runs on whatever a folder holds, merely
//!   because the folder is shown, so it runs in the shared tool sandbox
//!   ([`seeddesk_tool_sandbox`]): it reads exactly the file opened here,
//!   read-only, answers with one frame down a pipe, writes no file on the
//!   machine, and sees no home directory and no network, so a playlist or a
//!   link inside a film reaches nothing. When the sandbox cannot start, the
//!   file has no picture; nothing runs outside it.
//! - **The first lines of text.** Read here rather than converted, because a
//!   file that is text is already the preview of itself. A PDF and an SVG
//!   drawing begin with text as well, but theirs describes a picture and says
//!   nothing to a person, so it is not shown.
//!
//! A row's small mark shows neither a film nor text, so the list view asks
//! for pictures only ([`Job::whole`]) and starts no converter.
//!
//! What a file is, is read from its first bytes rather than from its name. A
//! name is what somebody typed; the bytes are what the file holds, and a
//! picture called `notes.txt` is still a picture.
//!
//! The one thing a name does decide is whether the file's contents are read.
//! Either the apparent name or the opened target's name saying it holds a key,
//! a passphrase, or somebody's credentials means this window does not read it,
//! because a grid of tiles draws what it finds whether or not anybody meant
//! to look at it.

use std::fs::File;
use std::io::{Read, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) mod cache;
mod frontier;
pub use frontier::Frontier;

use seeddesk_tool_sandbox::{Resource, ToolSandbox};
use seeddesk_wait::Wake;

use crate::app::Stamp;
use crate::picture::{self, Limits, Picture};
use crate::widget::WidgetSource;
use crate::widget_source;

/// How long the longer edge of a made picture is at most. Twice the width of
/// the largest box one is drawn in, so a tile stays sharp on a high-resolution
/// screen and is averaged down rather than stretched up on an ordinary one.
pub const THUMBNAIL: i32 = 240;
const READ_BYTES: usize = 4096;
/// The largest picture file read whole to be decoded here: far past any
/// photograph a camera writes, and a stop for a file that only claims to
/// be one.
const PICTURE_BYTES: u64 = 128 * 1024 * 1024;
/// Caps decoded dimensions at 16,384 px/edge and 64M total pixels (largest camera photos) because
/// every preview thread may hold one full buffer concurrently before downscaling.
const PICTURE_LIMITS: Limits = Limits {
    max_edge: 16_384,
    max_pixels: 64_000_000,
};
pub const TEXT_LINES: usize = 8;
const TEXT_COLUMNS: usize = 72;
/// How large a picture the larger look at one file ([`look`]) decodes, along
/// its longer edge: about as much as a window shows of it, and four MiB of
/// pixels at most.
pub const LOOK_EDGE: i32 = 1024;
/// How much of a text file the larger look reads, and how many of its lines
/// it keeps, each at most as wide as an ordinary editor's line.
const LOOK_BYTES: usize = 64 * 1024;
pub const LOOK_LINES: usize = 400;
const LOOK_COLUMNS: usize = 160;
/// How long a converter is given before it is stopped. Far above the tenth of
/// a second a photograph takes, and a stop for one that has hung.
const RENDER_LIMIT: Duration = Duration::from_secs(8);
/// The most previews that are ever made at once. Enough that a screen of
/// photographs fills in while it is being looked at.
const MAX_MAKERS: usize = 3;

/// Limits concurrent preview threads to processors/4 clamped to 1..=MAX_MAKERS: decoding or
/// converting saturates a CPU core, so smaller machines avoid desktop stutter.
fn makers() -> usize {
    let processors = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    (processors / 4).clamp(1, MAX_MAKERS)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preview {
    Picture(Arc<Picture>),
    /// The first lines of a text file, already cut to a drawable width.
    Lines(Vec<String>),
    Nothing,
    /// Nothing this window is willing to show: the name says the file holds a
    /// key, a passphrase, or something else nobody wants drawn on a screen
    /// somebody else can see. It is not read at all.
    Withheld,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub stamp: Stamp,
    pub generation: u64,
    /// The larger look somebody pressed Space for ([`look`]) rather than a
    /// tile.
    pub look: Option<LookTicket>,
    /// Whether a frame of a film and, for a tile, the first lines of text are
    /// wanted as well as a picture. A row's small mark shows neither.
    pub whole: bool,
}

/// Whether somebody still waits for one larger look. Stepping past a file
/// withdraws its ticket, so a worker never decodes a picture nobody will see.
#[derive(Clone, Debug, Default)]
pub struct LookTicket(Arc<std::sync::atomic::AtomicBool>);

impl LookTicket {
    pub fn withdraw(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn withdrawn(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl PartialEq for LookTicket {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for LookTicket {}

/// A larger look: what is drawn, and how large the picture in the file is,
/// in pixels, which is seldom the size it is drawn from. A frame borrowed
/// from a film's tile says nothing about the film, so it has no size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Looked {
    pub preview: Preview,
    pub original: Option<(i32, i32)>,
}

impl From<Preview> for Looked {
    fn from(preview: Preview) -> Self {
        Self {
            preview,
            original: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub stamp: Stamp,
    pub preview: Preview,
    /// [`Looked::original`], for a larger look at a picture.
    pub original: Option<(i32, i32)>,
    pub generation: u64,
    pub look: bool,
    /// [`Job::whole`], as it was asked.
    pub whole: bool,
}

impl Made {
    /// Whether this is all there is to show of the file, rather than only
    /// that it is no picture for a row's small mark.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.whole || matches!(self.preview, Preview::Picture(_) | Preview::Withheld)
    }
}

impl Job {
    /// Read the file and make what was asked for, or nothing once nobody
    /// waits for it any more.
    pub(crate) fn make(self, until: &Until<'_>) -> Option<Made> {
        let look_wanted = self.look.is_some();
        let convert = |file: &File, subject| thumbnail_with_patience(file, subject, until);
        let Looked { preview, original } = if look_wanted {
            look_with(&self.stamp.path, self.whole, until, convert)
        } else {
            of_with(&self.stamp.path, self.whole, until, convert).into()
        };
        (!until.given_up()).then_some(Made {
            stamp: self.stamp,
            preview,
            original,
            generation: self.generation,
            look: look_wanted,
            whole: self.whole,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn make_now(self) -> Made {
        self.make(&Until::FOREVER)
            .expect("nobody gives this reading up")
    }
}

/// Whether a reading is still wanted, asked between its steps, and what wakes
/// it out of a wait when the answer changes.
pub(crate) struct Until<'a> {
    given_up: &'a dyn Fn() -> bool,
    woken: Option<&'a Wake>,
}

impl Until<'_> {
    const FOREVER: Until<'static> = Until {
        given_up: &|| false,
        woken: None,
    };

    fn given_up(&self) -> bool {
        (self.given_up)()
    }
}

pub type Answers = dyn Fn(Made) -> bool + Send + Sync;

pub const PREVIEW_DEFINITION: WidgetSource = widget_source!(Definition);

/// Builds a file preview, reading only regular files because opening an unread FIFO/pipe blocks the
/// preview thread indefinitely.
pub fn of(path: &Path) -> Preview {
    of_with(path, true, &Until::FOREVER, |file, subject| {
        thumbnail_with_patience(file, subject, &Until::FOREVER)
    })
}

/// Larger Space-bar preview (LOOK_EDGE images, LOOK_LINES text). A film or converter-only picture
/// shows the frame its tile already took; only where no tile took one (`film`) is it taken here.
fn look_with(
    path: &Path,
    film: bool,
    until: &Until<'_>,
    convert: impl FnOnce(&File, Subject) -> Option<Picture>,
) -> Looked {
    let mut file = match open_preview(path) {
        Ok(file) => file,
        Err(preview) => return preview.into(),
    };
    let Some(head) = head_of(&mut file) else {
        return Preview::Nothing.into();
    };
    match Subject::of(&head, path) {
        Subject::Picture => {
            if file.rewind().is_err() {
                return Preview::Nothing.into();
            }
            decoded_within(&file, LOOK_EDGE, until).map_or_else(
                || Preview::Nothing.into(),
                |made| Looked {
                    preview: Preview::Picture(Arc::new(made.picture)),
                    original: Some(made.original),
                },
            )
        }
        subject @ (Subject::Film | Subject::Still) if film => {
            converted(file, subject, convert).into()
        }
        Subject::Words => look_at_words(file, head).into(),
        Subject::Film | Subject::Still | Subject::Other => Preview::Nothing.into(),
    }
}

fn look_at_words(file: File, head: Vec<u8>) -> Preview {
    let mut text = head;
    if file
        .take((LOOK_BYTES - text.len().min(LOOK_BYTES)) as u64)
        .read_to_end(&mut text)
        .is_err()
    {
        return Preview::Nothing;
    }
    text_lines_within(&text, LOOK_LINES, LOOK_COLUMNS).map_or(Preview::Nothing, Preview::Lines)
}

fn of_with(
    path: &Path,
    whole: bool,
    until: &Until<'_>,
    convert: impl FnOnce(&File, Subject) -> Option<Picture>,
) -> Preview {
    match open_preview(path) {
        Ok(file) => of_opened(file, path, whole, until, convert),
        Err(preview) => preview,
    }
}

/// `path` is only what the file is called; every byte comes from `file`.
fn of_opened(
    mut file: File,
    path: &Path,
    whole: bool,
    until: &Until<'_>,
    convert: impl FnOnce(&File, Subject) -> Option<Picture>,
) -> Preview {
    let Some(head) = head_of(&mut file) else {
        return Preview::Nothing;
    };
    match Subject::of(&head, path) {
        Subject::Picture => {
            if file.rewind().is_err() {
                return Preview::Nothing;
            }
            picture_or_nothing(decoded_within(&file, THUMBNAIL, until).map(|made| made.picture))
        }
        subject @ (Subject::Film | Subject::Still) if whole => converted(file, subject, convert),
        Subject::Words if whole => text_lines(&head).map_or(Preview::Nothing, Preview::Lines),
        _ => Preview::Nothing,
    }
}

fn converted(
    mut file: File,
    subject: Subject,
    convert: impl FnOnce(&File, Subject) -> Option<Picture>,
) -> Preview {
    if file.rewind().is_err() {
        return Preview::Nothing;
    }
    picture_or_nothing(convert(&file, subject))
}

fn picture_or_nothing(made: Option<Picture>) -> Preview {
    made.map_or(Preview::Nothing, |picture| {
        Preview::Picture(Arc::new(picture))
    })
}

/// Pin via O_PATH so type/target checks and readers never reopen path or re-traverse remote mounts.
fn open_preview(path: &Path) -> Result<File, Preview> {
    // Before anything is opened: a file whose name says it holds a key is one
    // this window does not read at all.
    if withheld(path) {
        return Err(Preview::Withheld);
    }
    // O_PATH follows ordinary file/directory links without opening a device
    // or waiting on a FIFO before its type is known.
    let pinned: File = rustix::fs::open(
        path,
        rustix::fs::OFlags::PATH | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|_| Preview::Nothing)?
    .into();
    if !pinned.metadata().map_err(|_| Preview::Nothing)?.is_file() {
        return Err(Preview::Nothing);
    }
    // descriptor-path: in-process this process inspects and reopens its own pinned inode.
    let held = PathBuf::from(format!("/proc/self/fd/{}", pinned.as_raw_fd()));
    let target = std::fs::read_link(&held).map_err(|_| Preview::Nothing)?;
    // procfs appends this marker to an unlinked file's former name. Check
    // both interpretations, including a real name ending with the marker.
    let undeleted = target.as_os_str().as_bytes().strip_suffix(b" (deleted)");
    if withheld(&target)
        || undeleted.is_some_and(|name| withheld(Path::new(std::ffi::OsStr::from_bytes(name))))
    {
        return Err(Preview::Withheld);
    }
    File::open(held).map_err(|_| Preview::Nothing)
}

pub use seeddesk_app_file_listing::privacy::withheld;

fn head_of(file: &mut File) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(READ_BYTES as u64).read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

/// Decodes a supported picture up to PICTURE_BYTES to fit within `edge`, rejecting headers past
/// PICTURE_LIMITS before pixel allocation. Already-small images are not upscaled so icons are scaled
/// only once by the tile.
fn decoded_within(file: &File, edge: i32, until: &Until<'_>) -> Option<picture::Fitted> {
    let bytes = whole_file(file, until)?;
    picture::decode_fitted(&bytes, PICTURE_LIMITS, edge, &|| until.given_up()).ok()
}

/// Every byte of a picture file, read piece by piece so that a reading from
/// slow storage ends soon after nobody wants it.
fn whole_file(file: &File, until: &Until<'_>) -> Option<Vec<u8>> {
    const PIECE: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    loop {
        if until.given_up() {
            return None;
        }
        let read = file.take(PIECE).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > PICTURE_BYTES {
            return None;
        }
        if read == 0 {
            return Some(bytes);
        }
    }
}

/// What a file holds, as far as a preview of it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subject {
    /// A picture the apps' shared reader reads.
    Picture,
    /// Moving pictures, which only the converter reads.
    Film,
    /// One picture only the converter reads.
    Still,
    /// Text, as far as its first bytes say.
    Words,
    /// Nothing a preview shows: sound, or the source of a page or a drawing.
    Other,
}

impl Subject {
    /// Sniffs the file's first bytes. Two containers hold films and sound alike under the same
    /// bytes, and only there does the name's ending tell them apart.
    fn of(head: &[u8], path: &Path) -> Self {
        let starts = |mark: &[u8]| head.starts_with(mark);
        let at = |offset: usize, mark: &[u8]| head.get(offset..offset + mark.len()) == Some(mark);
        let named = |ending: &str| {
            path.extension()
                .is_some_and(|found| found.eq_ignore_ascii_case(ending))
        };
        let film_unless = |sound: bool| if sound { Self::Other } else { Self::Film };
        if picture::Format::of(head).is_some() {
            return Self::Picture;
        }
        // MP4, MOV, HEIF, AVIF and M4A all name their brand in the first box.
        if at(4, b"ftyp") {
            return match head.get(8..12) {
                Some(b"M4A " | b"M4B " | b"M4P " | b"F4A " | b"F4B ") => Self::Other,
                Some(b"heic" | b"heix" | b"heim" | b"heis" | b"mif1" | b"avif") => Self::Still,
                _ => Self::Film,
            };
        }
        // TIFF in either byte order, and JPEG XL.
        if starts(b"II*\0") || starts(b"MM\0*") || starts(&[0xff, 0x0a]) {
            return Self::Still;
        }
        // Matroska and WebM.
        if starts(&[0x1a, 0x45, 0xdf, 0xa3]) {
            return film_unless(named("mka"));
        }
        // ASF, which is WMV and WMA.
        if starts(&[0x30, 0x26, 0xb2, 0x75]) {
            return film_unless(named("wma"));
        }
        if (starts(b"RIFF") && at(8, b"AVI "))
            || starts(b"FLV\x01")
            || starts(&[0x00, 0x00, 0x01, 0xba])
        {
            return Self::Film;
        }
        if describes_a_page(head) {
            return Self::Other;
        }
        Self::Words
    }
}

/// Whether text is a PDF, or an XML document whose outermost element is an
/// SVG drawing. A page that only contains a drawing is still text.
fn describes_a_page(head: &[u8]) -> bool {
    let mut rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    loop {
        rest = rest.trim_ascii_start();
        let after = |end: &[u8]| {
            rest.windows(end.len())
                .position(|window| window == end)
                .map(|found| &rest[found + end.len()..])
        };
        // What may stand before the outermost element. One that does not end
        // within the first bytes leaves the element unknown.
        let next = if rest.starts_with(b"<?") {
            after(b"?>")
        } else if rest.starts_with(b"<!--") {
            after(b"-->")
        } else if rest
            .get(..9)
            .is_some_and(|start| start.eq_ignore_ascii_case(b"<!doctype"))
        {
            let named = rest[9..].trim_ascii_start();
            if named.starts_with(b"svg") {
                return true;
            }
            after(b">")
        } else {
            break;
        };
        let Some(next) = next else {
            return false;
        };
        rest = next;
    }
    if rest.starts_with(b"%PDF-") {
        return true;
    }
    let Some(element) = rest.strip_prefix(b"<") else {
        return false;
    };
    let name = element
        .split(|byte| byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/'))
        .next()
        .unwrap_or_default();
    name == b"svg" || name.ends_with(b":svg")
}

/// Extracts preview text lines, rejecting NUL-containing or mostly-invalid UTF-8 files so binary
/// garbage falls back to showing file size.
fn text_lines(head: &[u8]) -> Option<Vec<String>> {
    text_lines_within(head, TEXT_LINES, TEXT_COLUMNS)
}

fn text_lines_within(head: &[u8], count: usize, columns: usize) -> Option<Vec<String>> {
    if head.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(head);
    let broken = text
        .chars()
        .filter(|character| *character == char::REPLACEMENT_CHARACTER)
        .count();
    if broken * 5 > text.chars().count() {
        return None;
    }
    let mut lines = Vec::new();
    for line in text.lines().take(count) {
        let mut drawn = String::new();
        for character in line.chars() {
            if drawn.chars().count() >= columns {
                break;
            }
            match character {
                // A tab is a jump the painter has no notion of, and every
                // other control character is a box or nothing at all.
                '\t' => drawn.push_str("    "),
                other if other.is_control() => drawn.push(' '),
                other => drawn.push(other),
            }
        }
        lines.push(drawn.trim_end().to_owned());
    }
    lines.iter().any(|line| !line.is_empty()).then_some(lines)
}

/// The machine's media converter, a declared installation requirement at this
/// fixed path, as for every other program that converts the person's media.
pub const CONVERTER: &str = "/usr/bin/ffmpeg";
/// The most one frame takes down the pipe: its pixels and the few words of
/// its size in front of them.
const FRAME_BYTES: u64 = THUMBNAIL as u64 * THUMBNAIL as u64 * 4 + FRAME_HEADER;
const FRAME_HEADER: u64 = 128;
/// How far into a film its picture is taken: a film often fades in from
/// black. A shorter one shows its first frame.
const PAST_THE_FADE: &str = "1";
/// The converter's private scratch, which lives in memory. It writes no
/// scratch file on its way from one file to one frame down a pipe; this
/// leaves it a little room and no more.
const SCRATCH_BYTES: u64 = 64 * 1024;
/// Resource limits matching wallpaper import: 2 GiB address space to decode any frame size, CPU
/// time capped at RENDER_LIMIT, file writes capped at FRAME_BYTES, and core dumps disabled.
const LIMITS: [(Resource, u64); 4] = [
    (Resource::AddressSpace, 2 * 1024 * 1024 * 1024),
    (Resource::Cpu, RENDER_LIMIT.as_secs()),
    (Resource::FileSize, FRAME_BYTES),
    (Resource::CoreDump, 0),
];

/// Takes one frame of a film, or the whole of a converter-only picture, via a bounded pipe read from
/// the converter so hangs or endless output are cut off, leaving no files on disk.
fn thumbnail_with_patience(file: &File, subject: Subject, until: &Until<'_>) -> Option<Picture> {
    let deadline = Instant::now() + RENDER_LIMIT;
    let patience = || deadline.checked_duration_since(Instant::now());
    thumbnail_within(Path::new(CONVERTER), file, subject, until, &patience)
}

fn thumbnail_within(
    converter: &Path,
    file: &File,
    subject: Subject,
    until: &Until<'_>,
    patience: &dyn Fn() -> Option<Duration>,
) -> Option<Picture> {
    let bound = Patience { until, patience };
    let take = |from: Option<&str>| render(converter_command(converter, file, from).ok()?, &bound);
    if subject == Subject::Film {
        if let Some(picture) = take(Some(PAST_THE_FADE)) {
            return Some(picture);
        }
        seeddesk_wait::Bound::remaining(&bound)?;
    }
    take(None)
}

/// How long a converter is waited for: until nobody wants its picture, and
/// never past its own time.
struct Patience<'a> {
    until: &'a Until<'a>,
    patience: &'a dyn Fn() -> Option<Duration>,
}

impl seeddesk_wait::Bound for Patience<'_> {
    fn remaining(&self) -> Option<Duration> {
        if self.until.given_up() {
            return None;
        }
        (self.patience)()
    }

    fn moved(&self) -> Option<&Wake> {
        self.until.woken
    }
}

/// `from` is how many seconds into the film its frame is taken, or its very
/// first frame.
fn converter_command(
    converter: &Path,
    file: &File,
    from: Option<&str>,
) -> std::io::Result<Command> {
    // Made small in its own shape, and never larger than it is.
    let fitted = format!(
        "scale='min({THUMBNAIL},iw)':'min({THUMBNAIL},ih)':force_original_aspect_ratio=decrease"
    );
    sandboxed(converter, file, |sandbox, input| {
        sandbox.args([
            "-v",
            "error",
            "-nostdin",
            "-protocol_whitelist",
            "file,pipe",
            "-threads",
            "1",
            "-filter_threads",
            "1",
        ]);
        if let Some(from) = from {
            sandbox.args(["-ss", from]);
        }
        sandbox
            .arg("-i")
            .arg(input)
            .args(["-an", "-sn", "-frames:v", "1", "-vf"])
            .arg(&fitted)
            .args([
                "-threads",
                "1",
                "-f",
                "image2pipe",
                "-c:v",
                "pam",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ]);
    })
}

fn render(mut command: Command, bound: &impl seeddesk_wait::Bound) -> Option<Picture> {
    bound.remaining()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    drop(command);

    // Stopped and reaped on every way out, a withdrawn reading included.
    let converting = crate::child::ReapChild(&mut child);
    let answer = converting.0.stdout.take()?;
    let frame = read_frame(answer, bound)?;
    let finished = seeddesk_wait::child_exit(converting.0, bound).ok()??;
    drop(converting);
    finished.success().then(|| picture_of(&frame))?
}

/// Runs program in the converter sandbox: anonymized read-only input, no host writes, SCRATCH_BYTES
/// private scratch, and LIMITS. Fails closed with no unsandboxed fallback.
fn sandboxed(
    program: &Path,
    file: &File,
    arguments: impl FnOnce(&mut ToolSandbox, &Path),
) -> std::io::Result<Command> {
    let mut sandbox = ToolSandbox::new(program);
    let input = sandbox.input(file, "source")?;
    arguments(&mut sandbox, &input);
    sandbox.scratch_limit(SCRATCH_BYTES);
    for (resource, maximum) in LIMITS {
        sandbox.limit(resource, maximum);
    }
    sandbox.command()
}

/// Reads all the converter says within bound; gives up at once past the most one frame takes and
/// stops waiting at bound if the converter stalls without closing stdout.
fn read_frame(
    mut answer: impl Read + std::os::fd::AsFd,
    bound: &impl seeddesk_wait::Bound,
) -> Option<Vec<u8>> {
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
    fcntl_setfl(&answer, fcntl_getfl(&answer).ok()? | OFlags::NONBLOCK).ok()?;
    let mut frame = Vec::new();
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        match answer.read(&mut chunk) {
            Ok(0) => return Some(frame),
            Ok(count) if (frame.len() + count) as u64 > FRAME_BYTES => return None,
            Ok(count) => frame.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let readable =
                    seeddesk_wait::ready(answer.as_fd(), seeddesk_wait::Interest::Readable, bound);
                if !readable.ok()? {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

/// The one frame the converter wrote, in the form it names itself: a few
/// lines giving its width and height, then red, green, blue and opacity for
/// every pixel. Anything short of that or past it is no picture.
fn picture_of(bytes: &[u8]) -> Option<Picture> {
    const END: &[u8] = b"ENDHDR\n";
    let header = bytes.len().min(FRAME_HEADER as usize);
    let end = bytes[..header]
        .windows(END.len())
        .position(|window| window == END)?;
    let mut lines = std::str::from_utf8(&bytes[..end]).ok()?.lines();
    if lines.next() != Some("P7") {
        return None;
    }
    let (mut width, mut height) = (None, None);
    for line in lines {
        match line.split_once(' ')? {
            ("WIDTH", value) => width = value.parse().ok(),
            ("HEIGHT", value) => height = value.parse().ok(),
            ("DEPTH", "4") | ("MAXVAL", "255") | ("TUPLTYPE", "RGB_ALPHA") => {}
            _ => return None,
        }
    }
    let (pixels, rest) = bytes[end + END.len()..].as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    let pixels = pixels
        .iter()
        .map(|[red, green, blue, alpha]| picture::argb(*red, *green, *blue, *alpha))
        .collect();
    Picture::new(
        width.filter(|edge| (1..=THUMBNAIL).contains(edge))?,
        height.filter(|edge| (1..=THUMBNAIL).contains(edge))?,
        pixels,
    )
}

fn run(jobs: &Frontier, send: &Answers) {
    while let Some((job, errand)) = jobs.take() {
        let made = job.make(&Until {
            given_up: &|| jobs.given_up(&errand),
            woken: errand.woken(),
        });
        jobs.finish(&errand);
        if made.is_some_and(|made| !send(made)) {
            return;
        }
    }
}

pub fn spawn(
    current: Arc<AtomicU64>,
    send: impl Fn(Made) -> bool + Send + Sync + 'static,
) -> Arc<Frontier> {
    let jobs = Arc::new(Frontier::new(current));
    let send = Arc::new(send);
    for index in 0..makers() {
        let jobs = Arc::clone(&jobs);
        let send = Arc::clone(&send);
        std::thread::Builder::new()
            .name(format!("file-explorer-previews-{index}"))
            .spawn(move || run(&jobs, &*send))
            .expect("a preview thread");
    }
    jobs
}

#[cfg(test)]
#[path = "preview_privacy_tests.rs"]
mod privacy_tests;

#[cfg(test)]
mod tests {
    use super::{
        of, picture_of, run, text_lines, withheld, Frontier, Job, Made, Picture, Preview, Subject,
        Until, CONVERTER, THUMBNAIL,
    };
    use crate::test_helpers::Directory;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const PATIENCE: Duration = Duration::from_secs(90);

    #[track_caller]
    fn scratch(name: &str) -> Directory {
        Directory::new(&format!("preview-{name}"))
    }

    fn a_picture(into: &Path, name: &str, width: u32, height: u32) -> PathBuf {
        let rgba: Vec<u8> = (0..width * height)
            .flat_map(|index| {
                let shade = if index % 2 == 0 { 40 } else { 220 };
                [shade, 120, 255 - shade, 255]
            })
            .collect();
        let path = into.join(name);
        let file = crate::png::encode(width, height, &rgba).expect("a picture encodes");
        seeddesk_atomic_file::write(&path, file).expect("a picture file");
        path
    }

    fn a_film(into: &Path) -> PathBuf {
        film_with(Path::new(CONVERTER), into)
    }

    /// What the converter makes of a film when no load can hurry it.
    fn converted(converter: &Path, file: &std::fs::File, subject: Subject) -> Option<Picture> {
        let deadline = Instant::now() + PATIENCE;
        super::thumbnail_within(converter, file, subject, &Until::FOREVER, &|| {
            deadline.checked_duration_since(Instant::now())
        })
    }

    fn thumbnail_into(converter: &Path, path: &Path) -> Option<Picture> {
        converted(converter, &super::open_preview(path).ok()?, Subject::Film)
    }

    /// A tile's preview of a file that no converter is started for.
    fn unconverted(path: &Path) -> Preview {
        super::of_with(path, true, &Until::FOREVER, |_, subject| {
            panic!("the converter was asked about {subject:?}")
        })
    }

    fn film_with(converter: &Path, into: &Path) -> PathBuf {
        film_of(converter, into, "testsrc=size=64x32:duration=1", "1")
    }

    fn film_of(converter: &Path, into: &Path, source: &str, frames: &str) -> PathBuf {
        let path = into.join("film.avi");
        let made = Command::new(converter)
            .args([
                "-v",
                "error",
                "-nostdin",
                "-y",
                "-filter_threads",
                "1",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(source)
            .args(["-frames:v", frames, "-threads", "1"])
            .arg(&path)
            .status()
            .expect("start the installed converter for a film fixture");
        assert!(
            made.success(),
            "the installed converter failed to create the film fixture: {made}"
        );
        path
    }

    #[test]
    fn a_failed_fixture_cannot_be_mistaken_for_a_missing_converter() {
        let scratch = scratch("failed-converter");
        let failure =
            std::panic::catch_unwind(|| film_with(Path::new("/usr/bin/false"), &scratch.path));
        assert!(failure.is_err(), "a failed fixture was silently skipped");
    }

    #[test]
    fn a_converter_is_waited_for_until_its_time_or_until_nobody_wants_it() {
        use seeddesk_wait::Bound;
        use std::cell::Cell;
        let left = Cell::new(Some(Duration::from_secs(8)));
        let unwanted = Cell::new(false);
        let given_up = || unwanted.get();
        let until = Until {
            given_up: &given_up,
            woken: None,
        };
        let patience = || left.get();
        let bound = super::Patience {
            until: &until,
            patience: &patience,
        };
        assert_eq!(bound.remaining(), Some(Duration::from_secs(8)));
        unwanted.set(true);
        assert_eq!(bound.remaining(), None, "left behind with time to spare");
        unwanted.set(false);
        left.set(None);
        assert_eq!(bound.remaining(), None, "out of time");
    }

    /// Leaving a folder must not wait out a converter still busy with it, so
    /// one that never answers is started and the folder left.
    #[test]
    fn leaving_the_folder_stops_a_converter_that_never_answers() {
        let scratch = scratch("left-behind");
        scratch.write("film", b"a film");
        let file = std::fs::File::open(scratch.join("film")).unwrap();
        let command = super::sandboxed(Path::new("/usr/bin/bash"), &file, |sandbox, _| {
            sandbox.args(["-c", "echo started >&2; exec sleep infinity"]);
        })
        .expect("the converter's sandbox");
        let generation = Arc::new(AtomicU64::new(1));
        let frontier = Arc::new(Frontier::new(Arc::clone(&generation)));
        frontier.show(
            vec![Job {
                stamp: crate::app::Stamp::unrevised(scratch.join("film"), 6),
                generation: 1,
                look: None,
                whole: true,
            }],
            |_| true,
        );
        let (_, errand) = frontier.take().expect("the job");
        // How often the reading asked whether it is still wanted: once before
        // it starts the converter, and again as it waits for it.
        let asked = Arc::new(seeddesk_wait::Shared::new(0_u32));
        let reading = {
            let (frontier, errand) = (Arc::clone(&frontier), Arc::clone(&errand));
            let asked = Arc::clone(&asked);
            std::thread::spawn(move || {
                super::render(
                    command,
                    &super::Patience {
                        until: &Until {
                            given_up: &|| {
                                let given_up = frontier.given_up(&errand);
                                asked.update(|asked| *asked += 1);
                                given_up
                            },
                            woken: errand.woken(),
                        },
                        patience: &|| Some(Duration::MAX),
                    },
                )
            })
        };
        drop(asked.wait_until(&seeddesk_wait::Forever, |asked| *asked >= 2));
        generation.store(2, std::sync::atomic::Ordering::Relaxed);
        frontier.show(Vec::new(), |_| true);
        // Returning at all is the claim: the converter sleeps for ever and
        // its time never runs out.
        assert_eq!(reading.join().unwrap(), None);
    }

    #[test]
    fn the_converter_writes_no_host_directory_and_answers_down_a_pipe() {
        let scratch = scratch("no-output-directory");
        scratch.write("film", b"a film");
        let file = std::fs::File::open(scratch.join("film")).unwrap();
        let command = super::converter_command(Path::new(CONVERTER), &file, None).unwrap();
        let arguments: Vec<String> = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        for writable in ["--bind", "--bind-try", "--dev-bind", "--dev-bind-try"] {
            assert!(
                !arguments.iter().any(|argument| argument == writable),
                "{writable} gives the converter a host directory: {arguments:?}"
            );
        }
        assert_eq!(arguments.last().map(String::as_str), Some("pipe:1"));
        let bytes = super::SCRATCH_BYTES.to_string();
        for scratch in ["/tmp", "/dev/shm"] {
            assert!(
                arguments
                    .windows(4)
                    .any(|window| window == ["--size", bytes.as_str(), "--tmpfs", scratch]),
                "{scratch} is unbounded: {arguments:?}"
            );
        }
    }

    fn answered(bytes: Vec<u8>) -> Option<Vec<u8>> {
        use std::io::Write;
        let (reader, mut writer) = std::io::pipe().unwrap();
        // A frame is more than a pipe holds, so it is written beside the
        // read; a writer the reader has given up on just stops.
        let writing = std::thread::spawn(move || {
            let _ = writer.write_all(&bytes);
        });
        let frame = super::read_frame(reader, &seeddesk_wait::Forever);
        writing.join().unwrap();
        frame
    }

    #[test]
    fn a_converter_that_says_more_than_a_frame_is_not_read_to_its_end() {
        let most = super::FRAME_BYTES as usize;
        assert_eq!(answered(vec![7; most]), Some(vec![7; most]));
        assert_eq!(answered(vec![7; most + 1]), None, "more than a frame");
        assert_eq!(answered(Vec::new()), Some(Vec::new()));
    }

    fn frame(header: &str, pixels: &[u8]) -> Vec<u8> {
        [header.as_bytes(), pixels].concat()
    }

    #[test]
    fn only_exactly_the_frame_it_announces_is_a_picture() {
        const HEADER: &str =
            "P7\nWIDTH 2\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n";
        let picture = picture_of(&frame(HEADER, &[1, 2, 3, 255, 4, 5, 6, 0])).expect("a frame");
        assert_eq!((picture.width(), picture.height()), (2, 1));
        assert_eq!(picture.pixels(), [0xff01_0203, 0x0004_0506]);
        for (header, pixels, why) in [
            (HEADER, 7, "a short frame"),
            (HEADER, 12, "more than a frame"),
            (HEADER, 0, "no pixels"),
            ("", 8, "no header"),
            ("P6\n2 1\n255\n", 8, "another form"),
            (
                "P7\nWIDTH 2\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nENDHDR\n",
                8,
                "another depth",
            ),
            ("P7\nWIDTH 2\nDEPTH 4\nENDHDR\n", 8, "no height"),
        ] {
            assert_eq!(picture_of(&frame(header, &vec![9; pixels])), None, "{why}");
        }
        let wide = THUMBNAIL + 1;
        let header = format!("P7\nWIDTH {wide}\nHEIGHT 1\nDEPTH 4\nENDHDR\n");
        let pixels = vec![9; wide as usize * 4];
        assert_eq!(picture_of(&frame(&header, &pixels)), None, "past a tile");
    }

    struct Deadline {
        passed: std::sync::atomic::AtomicBool,
        moved: seeddesk_wait::Wake,
    }

    impl seeddesk_wait::Bound for Deadline {
        fn remaining(&self) -> Option<Duration> {
            (!self.passed.load(std::sync::atomic::Ordering::SeqCst)).then_some(Duration::MAX)
        }

        fn moved(&self) -> Option<&seeddesk_wait::Wake> {
            Some(&self.moved)
        }
    }

    #[test]
    fn a_converter_that_never_ends_is_not_waited_for_past_its_time() {
        use std::io::Write;
        let (reader, mut writer) = std::io::pipe().unwrap();
        let deadline = Arc::new(Deadline {
            passed: false.into(),
            moved: seeddesk_wait::Wake::new().unwrap(),
        });
        let writing = {
            let deadline = Arc::clone(&deadline);
            std::thread::spawn(move || {
                writer
                    .write_all(&vec![7; super::FRAME_BYTES as usize])
                    .unwrap();
                deadline
                    .passed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                deadline.moved.wake().unwrap();
                // Still open: the converter has not ended.
                writer
            })
        };
        assert_eq!(super::read_frame(reader, &*deadline), None);
        drop(writing.join().unwrap());
        let (reader, writer) = std::io::pipe().unwrap();
        assert_eq!(super::read_frame(reader, &seeddesk_wait::Now), None);
        drop(writer);
    }

    fn limit(limits: &str, name: &str) -> [u64; 2] {
        let line = limits
            .lines()
            .find(|line| line.starts_with(name))
            .unwrap_or_else(|| panic!("no {name} in {limits}"));
        let words: Vec<_> = line[name.len()..].split_whitespace().collect();
        [words[0], words[1]].map(|word| {
            word.parse()
                .unwrap_or_else(|_| panic!("{name} is unbounded: {line}"))
        })
    }

    /// What the converter does to a film nobody vouches for is whatever the
    /// film makes it do, so a payload stands in for it here, in exactly the
    /// sandbox the converter is given.
    #[test]
    fn the_converter_sees_no_home_or_network_and_cannot_change_the_film() {
        let scratch = scratch("sandboxed");
        let host = scratch.path.join("films");
        std::fs::create_dir(&host).unwrap();
        let source = host.join("holiday.mp4");
        seeddesk_atomic_file::write(&source, b"the person's own film").unwrap();
        let file = std::fs::File::open(&source).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute() && home != Path::new("/"))
            .unwrap_or_else(|| "/home".into());
        let mut named = PathBuf::new();
        let past = (4 * super::SCRATCH_BYTES).to_string();
        let bound = super::SCRATCH_BYTES.to_string();
        let mut command = super::sandboxed(
            Path::new("/usr/bin/bash"),
            &file,
            |sandbox, input| {
                named = input.to_owned();
                sandbox
                    .arg("-c")
                    .arg(
                        r#"input="$1"
                           [ "$(cat "$input")" = "the person's own film" ] || { echo unreadable; exit 1; }
                           for name in "$2" "$3" "$4" /home /root /run /var /etc/passwd; do
                               if [ -e "$name" ]; then echo "visible: $name"; exit 1; fi
                           done
                           if (exec 3<>"$input") 2>/dev/null; then echo "opened the film for writing"; exit 1; fi
                           if (true >> "$input") 2>/dev/null; then echo "appended to the film"; exit 1; fi
                           if rm -f "$input" 2>/dev/null && [ ! -e "$input" ]; then echo "removed the film"; exit 1; fi
                           if (exec 3<>"/dev/tcp/127.0.0.1/$5") 2>/dev/null; then echo "reached the network"; exit 1; fi
                           for name in /tmp/fill /dev/shm/fill; do
                               if head -c "$6" /dev/zero > "$name" 2>/dev/null; then echo "filled $name"; exit 1; fi # atomic-write: exempt fills the bounded scratch on purpose; nothing reads it while it is written
                               [ "$(stat -c %s "$name")" -le "$7" ] || { echo "$name past its bound"; exit 1; }
                           done
                           if (true > /dev/kept) 2>/dev/null; then echo "wrote /dev/kept"; exit 1; fi
                           cat /proc/self/limits"#,
                    )
                    .arg("payload")
                    .arg(input)
                    .arg(&source)
                    .arg(&host)
                    .arg(&home)
                    .arg(&port)
                    .arg(&past)
                    .arg(&bound);
            },
        )
        .expect("the converter's sandbox");
        let ran = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("the sandbox starts");
        drop(command);
        assert!(
            ran.status.success(),
            "{}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
        assert_eq!(
            named,
            Path::new("/input/source"),
            "the film's own name is not handed over"
        );
        assert_eq!(
            std::fs::read(&source).unwrap(),
            b"the person's own film",
            "the film is unchanged"
        );
        // A connect completes its handshake before it returns, so any
        // connection the payload made is queued here by the time it exited.
        let accepted = listener.accept();
        assert!(
            matches!(&accepted, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "{accepted:?}"
        );
        let limits = String::from_utf8(ran.stdout).unwrap();
        for (name, resource) in [
            ("Max address space", super::Resource::AddressSpace),
            ("Max cpu time", super::Resource::Cpu),
            ("Max file size", super::Resource::FileSize),
            ("Max core file size", super::Resource::CoreDump),
        ] {
            let (_, maximum) = super::LIMITS
                .into_iter()
                .find(|(bounded, _)| *bounded == resource)
                .expect("a bound of the converter's");
            for value in limit(&limits, name) {
                assert!(value <= maximum, "{name}: {value} past {maximum}");
            }
        }
    }

    #[test]
    fn a_converter_that_cannot_run_sandboxed_never_runs_at_all() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = scratch("unsandboxed");
        let film = a_film(&scratch.path);
        let marker = scratch.path.join("ran");
        let outside = scratch.path.join("converter");
        seeddesk_atomic_file::write(
            &outside,
            format!(
                "#!/bin/sh
touch '{}'
",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o700)).unwrap();
        for converter in [
            outside.as_path(),
            Path::new("/usr/bin/seeddesk-absent-converter"),
        ] {
            assert_eq!(thumbnail_into(converter, &film), None);
            assert!(!marker.exists(), "{} ran unsandboxed", converter.display());
        }
    }

    #[test]
    fn previews_are_made_by_a_few_threads_and_never_by_the_whole_machine() {
        assert!((1..=super::MAX_MAKERS).contains(&super::makers()));
    }

    #[test]
    fn what_a_file_is_is_read_from_its_bytes_and_not_from_its_name() {
        let of = |head: &[u8]| Subject::of(head, Path::new("/home/somebody/notes.txt"));
        for head in [
            b"\0\0\0 ftypisom".as_slice(),
            b"\0\0\0 ftypqt  ",
            b"RIFF\0\0\0\0AVI LIST",
            b"FLV\x01",
            &[0x1a, 0x45, 0xdf, 0xa3],
            &[0x30, 0x26, 0xb2, 0x75],
            &[0x00, 0x00, 0x01, 0xba],
        ] {
            assert_eq!(of(head), Subject::Film, "{head:?}");
        }
        for head in [
            b"\0\0\0 ftypheic".as_slice(),
            b"\0\0\0 ftypavif",
            b"II*\0",
            b"MM\0*",
            &[0xff, 0x0a],
        ] {
            assert_eq!(of(head), Subject::Still, "{head:?}");
        }
        for head in [
            b"\x89PNG\r\n\x1a\n".as_slice(),
            &[0xff, 0xd8, 0xff, 0xe0],
            b"GIF89a...",
            b"RIFF\0\0\0\0WEBPVP8 ",
        ] {
            assert_eq!(of(head), Subject::Picture, "{head:?}");
        }
        assert_eq!(of(b"hello, world"), Subject::Words);
        assert_eq!(of(b""), Subject::Words);
    }

    #[test]
    fn sound_is_never_handed_to_the_converter() {
        for brand in [b"M4A ", b"M4B ", b"M4P "] {
            let head = [b"\0\0\0 ftyp".as_slice(), brand].concat();
            assert_eq!(
                Subject::of(&head, Path::new("/music/song.mp4")),
                Subject::Other
            );
        }
        let matroska = [0x1a, 0x45, 0xdf, 0xa3];
        let asf = [0x30, 0x26, 0xb2, 0x75];
        for (head, name, subject) in [
            (matroska, "song.mka", Subject::Other),
            (matroska, "SONG.MKA", Subject::Other),
            (matroska, "film.mkv", Subject::Film),
            (asf, "song.wma", Subject::Other),
            (asf, "film.wmv", Subject::Film),
        ] {
            assert_eq!(Subject::of(&head, Path::new(name)), subject, "{name}");
        }
        assert_ne!(
            Subject::of(b"RIFF\0\0\0\0WAVEfmt ", Path::new("song.wav")),
            Subject::Film
        );
    }

    #[test]
    fn the_source_of_a_page_or_a_drawing_is_not_quoted() {
        for head in [
            "%PDF-1.7\n1 0 obj",
            "<svg xmlns=\"http://www.w3.org/2000/svg\">",
            "\u{feff}<?xml version=\"1.0\"?>\n<!-- made by hand -->\n<svg>",
            "<?xml version='1.0'?><!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\"",
            "<?xml version='1.0'?>\n<s:svg xmlns:s='http://www.w3.org/2000/svg'/>",
        ] {
            assert_eq!(
                Subject::of(head.as_bytes(), Path::new("notes.txt")),
                Subject::Other,
                "{head}"
            );
        }
        for head in [
            "about %PDF-1.7 files",
            "<!DOCTYPE html><html><body><svg></svg></body></html>",
            "<?xml version='1.0'?><note>an svg</note>",
            "<!-- a comment that does not end <svg>",
            "<svgish>",
            "fn main() {}",
        ] {
            assert_eq!(
                Subject::of(head.as_bytes(), Path::new("notes.txt")),
                Subject::Words,
                "{head}"
            );
        }
        let scratch = scratch("sources");
        scratch.write("drawing.svg", "<svg><path d='M0 0'/></svg>");
        scratch.write("paper.pdf", "%PDF-1.4\n%words\n");
        for name in ["drawing.svg", "paper.pdf"] {
            let path = scratch.join(name);
            assert_eq!(unconverted(&path), Preview::Nothing);
            let looked = super::look_with(&path, true, &Until::FOREVER, |_, _| {
                panic!("no converter for {name}")
            });
            assert_eq!(looked.preview, Preview::Nothing);
        }
    }

    #[test]
    fn a_small_mark_asks_for_a_picture_and_nothing_else() {
        let scratch = scratch("marks");
        scratch.write("notes.txt", "hello");
        scratch.write("film.avi", b"RIFF\0\0\0\0AVI LIST");
        a_picture(&scratch.path, "stripes.png", 64, 32);
        let mark = |name: &str| {
            super::of_with(&scratch.join(name), false, &Until::FOREVER, |_, _| {
                panic!("a converter was started for a small mark")
            })
        };
        assert_eq!(mark("notes.txt"), Preview::Nothing);
        assert_eq!(mark("film.avi"), Preview::Nothing);
        assert!(matches!(mark("stripes.png"), Preview::Picture(_)));
    }

    #[test]
    fn a_picture_is_decoded_here_and_never_handed_to_a_converter() {
        let scratch = scratch("decoded");
        let path = a_picture(&scratch.path, "stripes.png", 64, 32);
        let Preview::Picture(picture) = unconverted(&path) else {
            panic!("a picture file has a picture preview");
        };
        assert_eq!((picture.width(), picture.height()), (64, 32));
        assert!(
            picture.pixels().iter().all(|pixel| pixel >> 24 == 0xff),
            "with no room around it"
        );
        let renamed = scratch.path.join("notes.txt");
        std::fs::rename(&path, &renamed).expect("the same picture, renamed");
        assert!(matches!(unconverted(&renamed), Preview::Picture(_)));
    }

    #[test]
    fn a_large_picture_is_reduced_to_one_tile_and_keeps_its_shape() {
        let scratch = scratch("reduced");
        let path = a_picture(&scratch.path, "wide.png", 800, 200);
        let Preview::Picture(picture) = unconverted(&path) else {
            panic!("a picture file has a picture preview");
        };
        assert_eq!(
            (picture.width(), picture.height()),
            (THUMBNAIL, THUMBNAIL / 4)
        );
    }

    #[test]
    fn a_reading_nobody_wants_any_more_has_no_answer() {
        let scratch = scratch("withdrawn");
        let path = a_picture(&scratch.path, "wide.png", 64, 32);
        let job = Job {
            stamp: crate::app::Stamp::unrevised(path, 1),
            generation: 1,
            look: None,
            whole: true,
        };
        let asked = std::cell::Cell::new(0);
        let until = Until {
            given_up: &|| {
                asked.set(asked.get() + 1);
                asked.get() > 1
            },
            woken: None,
        };
        assert_eq!(job.clone().make(&until), None);
        assert!(matches!(job.make_now().preview, Preview::Picture(_)));
    }

    #[test]
    fn a_picture_past_the_bounds_is_refused_before_it_is_decoded() {
        let scratch = scratch("too-large");
        // A PNG header claiming forty thousand pixels a side, and nothing
        // behind it: refused from the header, with nothing allocated for
        // the pixels and no converter asked to try instead.
        let mut claim = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        claim.extend_from_slice(&40_000_u32.to_be_bytes());
        claim.extend_from_slice(&40_000_u32.to_be_bytes());
        claim.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        scratch.write("huge.png", &claim);
        assert_eq!(unconverted(&scratch.join("huge.png")), Preview::Nothing);
    }

    #[test]
    fn text_that_starts_like_a_bitmap_is_quoted_rather_than_converted() {
        let scratch = scratch("bitmap-lookalike");
        scratch.write("note", "BM, said the note, and stopped.");
        assert_eq!(
            unconverted(&scratch.join("note")),
            Preview::Lines(vec!["BM, said the note, and stopped.".to_owned()])
        );
    }

    #[test]
    fn a_name_that_says_it_holds_a_key_is_never_looked_inside() {
        for name in [
            "secret.txt",
            "SECRETS.yaml",
            "my-secret-plans.png",
            "passwords.csv",
            "passphrase.txt",
            "credentials",
            "aws_credentials.json",
            "private_key.txt",
            "id_rsa",
            "id_rsa.pub",
            "id_ed25519",
            "server.pem",
            "wildcard.KEY",
            "vault.kdbx",
            "backup.gpg",
            "site.crt",
            ".env",
            ".env.production",
            ".netrc",
            ".git-credentials",
            "shadow",
            "wallet.dat",
        ] {
            assert!(
                withheld(&PathBuf::from("/home/somebody").join(name)),
                "{name} would have been read"
            );
        }
        for name in [
            "notes.txt",
            "holiday.png",
            "keyboard-layout.md",
            "monkey.jpg",
            "report.pdf",
            "Makefile",
            ".envrc",
            "der.txt",
            ".pem",
        ] {
            assert!(
                !withheld(&PathBuf::from("/home/somebody").join(name)),
                "{name} was refused for no good reason"
            );
        }
    }

    #[test]
    fn everything_in_a_directory_of_keys_is_left_alone() {
        for directory in [
            "/home/somebody/.ssh",
            "/home/somebody/.gnupg",
            "/srv/secrets",
        ] {
            assert!(withheld(&PathBuf::from(directory).join("notes.txt")));
            let nested = PathBuf::from(directory).join("customer/archive/notes.txt");
            assert!(withheld(&nested));
            // Even an absent descendant is withheld before metadata or open.
            assert_eq!(unconverted(&nested), Preview::Withheld);
        }
        for directory in [
            "/home/somebody/photos",
            "/srv/secrets-backup/customer",
            "/home/somebody/.ssh-backup",
        ] {
            assert!(!withheld(&PathBuf::from(directory).join("notes.txt")));
        }
    }

    #[test]
    fn a_withheld_file_is_not_even_opened() {
        let scratch = scratch("withheld");
        scratch.write("secret-notes.txt", "the passphrase is hunter2");
        assert_eq!(of(&scratch.join("secret-notes.txt")), Preview::Withheld);

        scratch.write("notes.txt", "ordinary words");
        assert_eq!(
            of(&scratch.join("notes.txt")),
            Preview::Lines(vec!["ordinary words".to_owned()])
        );
    }

    #[test]
    fn a_picture_whose_name_says_it_is_private_is_not_decoded_either() {
        let scratch = scratch("withheld-picture");
        let path = a_picture(&scratch.path, "picture.png", 8, 8);
        let private = scratch.path.join("secret.png");
        std::fs::rename(&path, &private).expect("the same picture, renamed");
        assert_eq!(of(&private), Preview::Withheld);
    }

    #[test]
    fn the_first_lines_of_a_text_file_are_what_is_quoted() {
        let lines = text_lines(b"one\ntwo\tthree\nfour").expect("text");
        assert_eq!(lines[0], "one");
        assert_eq!(lines[1], "two    three", "a tab is drawn as room");
        assert_eq!(lines.len(), 3);
        assert_eq!(text_lines(b"a\0b"), None, "a zero byte is not text");
        assert_eq!(text_lines(b"   \n \n"), None, "and blank lines say nothing");
        let long = "x".repeat(400);
        let cut = text_lines(long.as_bytes()).expect("text");
        assert!(cut[0].chars().count() <= 72);
        let many = "line\n".repeat(40);
        assert_eq!(text_lines(many.as_bytes()).expect("text").len(), 8);
    }

    #[test]
    fn a_text_file_previews_as_its_own_first_lines() {
        let scratch = scratch("text");
        scratch.write("notes.txt", "hello\nthere\n");
        assert_eq!(
            of(&scratch.join("notes.txt")),
            Preview::Lines(vec!["hello".to_owned(), "there".to_owned()])
        );
    }

    #[test]
    fn a_file_with_nothing_to_show_previews_as_nothing() {
        let scratch = scratch("nothing");
        scratch.write("empty", b"");
        assert_eq!(of(&scratch.join("empty")), Preview::Nothing);
        scratch.write("binary", [0_u8, 1, 2, 3, 0, 9]);
        assert_eq!(of(&scratch.join("binary")), Preview::Nothing);
        assert_eq!(of(&scratch.join("gone")), Preview::Nothing);
    }

    #[test]
    fn a_film_previews_as_one_frame_in_its_own_shape() {
        let scratch = scratch("film");
        // A film of one frame ends long before the moment past the fade, so
        // its first frame stands for it.
        let path = a_film(&scratch.path);
        let film = |path: &Path| {
            super::of_with(path, true, &Until::FOREVER, |file, subject| {
                assert_eq!(subject, Subject::Film);
                converted(Path::new(CONVERTER), file, subject)
            })
        };
        let Preview::Picture(picture) = film(&path) else {
            panic!("a film has a picture preview");
        };
        assert_eq!((picture.width(), picture.height()), (64, 32));
        assert!(picture.pixels().iter().all(|pixel| pixel >> 24 == 0xff));
    }

    #[test]
    fn a_film_that_begins_in_black_is_shown_past_its_fade() {
        let scratch = scratch("fade");
        let path = film_of(
            Path::new(CONVERTER),
            &scratch.path,
            "color=c=black:size=64x32:rate=10:duration=1[a];\
             color=c=white:size=64x32:rate=10:duration=1[b];[a][b]concat",
            "20",
        );
        let picture = thumbnail_into(Path::new(CONVERTER), &path).expect("a frame");
        assert!(
            picture.pixel(32, 16) & 0xff > 200,
            "{:08x} is not the white the film fades to",
            picture.pixel(32, 16)
        );
    }

    #[test]
    fn a_file_that_only_claims_to_be_a_picture_has_no_preview() {
        let scratch = scratch("scratch");
        scratch.write(
            "claims.png",
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 9, 9],
        );
        assert_eq!(of(&scratch.join("claims.png")), Preview::Nothing);
        // It says it is a film and it is not, which is the file that makes a
        // converter fail after it has already been started.
        let path = scratch.join("claims.avi");
        scratch.write("claims.avi", b"RIFF\x04\0\0\0AVI 9999");
        assert_eq!(of(&path), Preview::Nothing);
        assert_eq!(thumbnail_into(Path::new(CONVERTER), &path), None);
    }

    #[test]
    fn a_missing_file_makes_no_picture() {
        let scratch = scratch("missing");
        assert_eq!(of(&scratch.path.join("not-created.png")), Preview::Nothing);
    }

    #[test]
    fn the_threads_answer_what_they_are_asked_and_drop_what_is_stale() {
        let scratch = scratch("threads");
        scratch.write("notes.txt", "hello");
        let generation = Arc::new(AtomicU64::new(2));
        let stamp = super::Stamp::of(&crate::files::list(&scratch.path).unwrap()[0]);
        let jobs = Frontier::new(generation);
        let job = |generation| Job {
            stamp: stamp.clone(),
            generation,
            look: None,
            whole: true,
        };
        jobs.show(vec![job(1), job(2)], |_| true);
        let made: Arc<Mutex<Vec<Made>>> = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&made);
        // The window goes once it has the one answer.
        run(&jobs, &move |answer| {
            collected.lock().expect("the collector").push(answer);
            false
        });
        let made = made.lock().expect("the collector");
        assert_eq!(made.len(), 1, "the stale job was never made");
        assert_eq!(made[0].preview, Preview::Lines(vec!["hello".to_owned()]));
        assert_eq!(made[0].generation, 2);
    }
}
