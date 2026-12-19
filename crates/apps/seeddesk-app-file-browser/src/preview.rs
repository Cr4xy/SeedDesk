//! What one file looks like, small enough to draw beside its name.
//!
//! Two kinds of preview are worth making and both are made away from the
//! window, because either can take longer than a frame.
//!
//! - **A picture.** A photograph, a drawing, or the first frame of a film,
//!   fitted into one square. A picture in any format the apps' shared reader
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
//!   file that is text is already the preview of itself.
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

use seeddesk_tool_sandbox::{Resource, ToolSandbox};

use crate::app::Stamp;
use crate::picture::{self, Limits, Picture};
use crate::queue::Queue;
use crate::widget::WidgetSource;
use crate::widget_source;

/// How large a made picture is, on its own grid. Twice the largest box one is
/// drawn in, so a tile stays sharp on a high-resolution screen and is averaged
/// down rather than stretched up on an ordinary one.
pub const THUMBNAIL: i32 = 192;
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
    pub look: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub stamp: Stamp,
    pub preview: Preview,
    pub generation: u64,
    pub look: bool,
}

pub type Answers = dyn Fn(Made) -> bool + Send + Sync;

pub const PREVIEW_DEFINITION: WidgetSource = widget_source!(Definition);

/// Builds a file preview, reading only regular files because opening an unread FIFO/pipe blocks the
/// preview thread indefinitely.
pub fn of(path: &Path) -> Preview {
    of_with(path, |file| thumbnail_with_patience(file, RENDER_LIMIT))
}

/// Larger Space-bar preview (LOOK_EDGE images, LOOK_LINES text). Intentionally returns Nothing for
/// films and converter-only pictures so callers reuse the existing tile frame instead of running a
/// second conversion.
pub fn look(path: &Path) -> Preview {
    let mut file = match open_preview(path) {
        Ok(file) => file,
        Err(preview) => return preview,
    };
    let Some(head) = head_of(&mut file) else {
        return Preview::Nothing;
    };
    if picture::Format::of(&head).is_some() {
        if file.rewind().is_err() {
            return Preview::Nothing;
        }
        return decoded_within(&file, LOOK_EDGE).map_or(Preview::Nothing, |picture| {
            Preview::Picture(Arc::new(picture))
        });
    }
    if is_film_or_other_picture(&head) {
        return Preview::Nothing;
    }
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

fn of_with(path: &Path, convert: impl FnOnce(&File) -> Option<Picture>) -> Preview {
    match open_preview(path) {
        Ok(file) => of_opened(file, convert),
        Err(preview) => preview,
    }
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

fn of_opened(mut file: File, convert: impl FnOnce(&File) -> Option<Picture>) -> Preview {
    let Some(head) = head_of(&mut file) else {
        return Preview::Nothing;
    };
    let picture = picture::Format::of(&head).is_some();
    if !picture && !is_film_or_other_picture(&head) {
        return text_lines(&head).map_or(Preview::Nothing, Preview::Lines);
    }
    if file.rewind().is_err() {
        return Preview::Nothing;
    }
    let made = if picture {
        decoded(&file)
    } else {
        convert(&file)
    };
    made.map_or(Preview::Nothing, |picture| {
        Preview::Picture(Arc::new(picture))
    })
}

pub use seeddesk_app_file_listing::privacy::withheld;

fn head_of(file: &mut File) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(READ_BYTES as u64).read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

/// Decodes a supported picture up to PICTURE_BYTES, rejecting headers past PICTURE_LIMITS before
/// pixel allocation. Already-small images are not upscaled so icons are scaled only once by the
/// tile.
fn decoded(file: &File) -> Option<Picture> {
    decoded_within(file, THUMBNAIL).map(Picture::squared)
}

fn decoded_within(file: &File, edge: i32) -> Option<Picture> {
    let mut bytes = Vec::new();
    file.take(PICTURE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > PICTURE_BYTES {
        return None;
    }
    let picture = picture::decode(&bytes, PICTURE_LIMITS).ok()?;
    Some(picture.fitted_within(edge, edge))
}

/// Sniffs container magic bytes for films and converter-only images. Audio-only containers are
/// intentionally excluded because they have no frame and spawning ffmpeg costs ~0.1s per file.
fn is_film_or_other_picture(head: &[u8]) -> bool {
    let starts = |mark: &[u8]| head.starts_with(mark);
    let at = |offset: usize, mark: &[u8]| {
        head.len() >= offset + mark.len() && &head[offset..offset + mark.len()] == mark
    };
    let riff = starts(b"RIFF") && at(8, b"AVI ");
    starts(b"II*\0")
        || starts(b"MM\0*")
        || starts(&[0xff, 0x0a])
        || riff
        // MP4, MOV, HEIF, and AVIF all name their brand in the first box.
        || at(4, b"ftyp")
        // Matroska and WebM.
        || starts(&[0x1a, 0x45, 0xdf, 0xa3])
        || starts(b"FLV\x01")
        || starts(&[0x00, 0x00, 0x01, 0xba])
        || starts(&[0x30, 0x26, 0xb2, 0x75])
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
const FRAME_BYTES: u64 = THUMBNAIL as u64 * THUMBNAIL as u64 * 4;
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

/// Extracts the first frame into a square picture via a bounded pipe read from the converter so
/// hangs or endless output are cut off, leaving no files on disk.
pub fn thumbnail(path: &Path) -> Option<Picture> {
    thumbnail_with_patience(&open_preview(path).ok()?, RENDER_LIMIT)
}

fn thumbnail_with_patience(file: &File, patience: Duration) -> Option<Picture> {
    thumbnail_within(Path::new(CONVERTER), file, patience)
}

fn thumbnail_within(converter: &Path, file: &File, patience: Duration) -> Option<Picture> {
    render(converter_command(converter, file).ok()?, patience)
}

fn converter_command(converter: &Path, file: &File) -> std::io::Result<Command> {
    let fitted = format!(
        "scale={THUMBNAIL}:{THUMBNAIL}:force_original_aspect_ratio=decrease,\
         pad={THUMBNAIL}:{THUMBNAIL}:(ow-iw)/2:(oh-ih)/2:color=black@0"
    );
    sandboxed(converter, file, |sandbox, input| {
        sandbox
            .args([
                "-v",
                "error",
                "-nostdin",
                "-protocol_whitelist",
                "file,pipe",
                "-threads",
                "1",
                "-filter_threads",
                "1",
                "-i",
            ])
            .arg(input)
            .args(["-an", "-sn", "-frames:v", "1", "-vf"])
            .arg(&fitted)
            .args([
                "-threads", "1", "-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1",
            ]);
    })
}

fn render(mut command: Command, patience: Duration) -> Option<Picture> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    drop(command);

    // Stopped and reaped on every way out, the deadline included.
    let converting = crate::child::ReapChild(&mut child);
    let answer = converting.0.stdout.take()?;
    let frame = within_patience(
        |bound| {
            let frame = read_frame(answer, &bound)?;
            let finished = seeddesk_wait::child_exit(converting.0, &bound).ok()??;
            finished.success().then_some(frame)
        },
        Instant::now,
        patience,
    );
    drop(converting);
    picture_of(&frame?, THUMBNAIL, THUMBNAIL)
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

/// Reads exactly one frame followed by EOF within bound; rejects extra bytes immediately and stops
/// waiting at bound if the converter stalls without closing stdout.
fn read_frame(
    mut answer: impl Read + std::os::fd::AsFd,
    bound: &impl seeddesk_wait::Bound,
) -> Option<Vec<u8>> {
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
    fcntl_setfl(&answer, fcntl_getfl(&answer).ok()? | OFlags::NONBLOCK).ok()?;
    let mut frame = Vec::with_capacity(FRAME_BYTES as usize);
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        match answer.read(&mut chunk) {
            Ok(0) => return (frame.len() as u64 == FRAME_BYTES).then_some(frame),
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

/// Does `work` for as long as `patience` allows on `clock`: what it answered,
/// or nothing once the patience ran out first. `work` waits within the bound
/// it is handed, so it ends the moment the converter does.
fn within_patience<T>(
    work: impl FnOnce(&dyn Fn() -> Option<Duration>) -> Option<T>,
    clock: impl Fn() -> Instant,
    patience: Duration,
) -> Option<T> {
    let deadline = clock() + patience;
    work(&|| deadline.checked_duration_since(clock()))
}

/// Raw `bgra` bytes as the picture they are. That byte order is one
/// `ARGB8888` word per pixel on a little-endian machine, which is the order
/// this window is drawn in, so the pixels are read rather than converted.
fn picture_of(bytes: &[u8], width: i32, height: i32) -> Option<Picture> {
    let pixels = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    Picture::new(width, height, pixels)
}

pub fn run(jobs: &Queue<Job>, current: &AtomicU64, send: &Answers) {
    while let Some(job) = jobs.take() {
        // A file in a directory the window has left is nobody's question any
        // more, however long it waited to be asked.
        if job.generation != current.load(Ordering::Relaxed) {
            continue;
        }
        let preview = if job.look {
            look(&job.stamp.path)
        } else {
            of(&job.stamp.path)
        };
        if !send(Made {
            stamp: job.stamp,
            preview,
            generation: job.generation,
            look: job.look,
        }) {
            return;
        }
    }
}

pub fn spawn(
    current: Arc<AtomicU64>,
    send: impl Fn(Made) -> bool + Send + Sync + 'static,
) -> Arc<Queue<Job>> {
    let jobs = Arc::new(Queue::new());
    let send = Arc::new(send);
    for index in 0..makers() {
        let jobs = Arc::clone(&jobs);
        let current = Arc::clone(&current);
        let send = Arc::clone(&send);
        std::thread::Builder::new()
            .name(format!("file-explorer-previews-{index}"))
            .spawn(move || run(&jobs, &current, &*send))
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
        is_film_or_other_picture, of, of_with, picture_of, run, text_lines, thumbnail,
        thumbnail_within, withheld, Job, Made, Picture, Preview, CONVERTER, THUMBNAIL,
    };
    use crate::queue::Queue;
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

    fn thumbnail_into(converter: &Path, path: &Path) -> Option<Picture> {
        let file = super::open_preview(path).ok()?;
        thumbnail_within(converter, &file, PATIENCE)
    }

    fn film_with(converter: &Path, into: &Path) -> PathBuf {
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
            .arg("testsrc=size=64x32:duration=1")
            .args(["-frames:v", "1", "-threads", "1"])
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
    fn conversion_checks_can_wait_beyond_the_desktops_deadline() {
        use std::cell::Cell;
        for (patience, expected) in [(super::RENDER_LIMIT, false), (PATIENCE, true)] {
            let start = Instant::now();
            let elapsed = Cell::new(Duration::ZERO);
            let result = super::within_patience(
                |bound| {
                    elapsed.set(Duration::from_secs(9));
                    bound().map(|_| ())
                },
                || start + elapsed.get(),
                patience,
            );
            assert_eq!(result.is_some(), expected);
        }
    }

    #[test]
    fn the_converter_writes_no_host_directory_and_answers_down_a_pipe() {
        let scratch = scratch("no-output-directory");
        scratch.write("film", b"a film");
        let file = std::fs::File::open(scratch.join("film")).unwrap();
        let command = super::converter_command(Path::new(CONVERTER), &file).unwrap();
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
    fn only_exactly_one_frame_and_the_end_of_the_pipe_is_an_answer() {
        let whole = super::FRAME_BYTES as usize;
        assert_eq!(answered(vec![7; whole]), Some(vec![7; whole]));
        assert_eq!(answered(vec![7; whole - 1]), None, "a short frame");
        assert_eq!(answered(vec![7; whole + 1]), None, "more than a frame");
        assert_eq!(answered(Vec::new()), None, "nothing at all");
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
        assert!(is_film_or_other_picture(b"\0\0\0 ftypisom"));
        assert!(is_film_or_other_picture(b"\0\0\0 ftypheic"));
        assert!(is_film_or_other_picture(b"RIFF\0\0\0\0AVI LIST"));
        assert!(is_film_or_other_picture(&[0x1a, 0x45, 0xdf, 0xa3]));
        assert!(is_film_or_other_picture(b"II*\0"));
        assert!(
            !is_film_or_other_picture(b"RIFF\0\0\0\0WAVEfmt "),
            "sound has no frame"
        );
        assert!(!is_film_or_other_picture(b"hello, world"));
        assert!(!is_film_or_other_picture(b""));
        for head in [
            b"\x89PNG\r\n\x1a\n".as_slice(),
            &[0xff, 0xd8, 0xff, 0xe0],
            b"GIF89a...",
            b"RIFF\0\0\0\0WEBPVP8 ",
        ] {
            assert!(crate::picture::Format::of(head).is_some());
            assert!(!is_film_or_other_picture(head), "{head:?}");
        }
    }

    #[test]
    fn a_picture_is_decoded_here_and_never_handed_to_a_converter() {
        let scratch = scratch("decoded");
        let path = a_picture(&scratch.path, "stripes.png", 64, 32);
        let Preview::Picture(picture) =
            of_with(&path, |_| panic!("a picture the shared reader reads"))
        else {
            panic!("a picture file has a picture preview");
        };
        assert_eq!((picture.width(), picture.height()), (64, 64));
        assert_eq!(picture.pixel(32, 2) >> 24, 0, "the room above");
        assert_eq!(picture.pixel(32, 62) >> 24, 0, "and below");
        assert_eq!(picture.pixel(32, 32) >> 24, 0xff, "and the picture itself");
        let renamed = scratch.path.join("notes.txt");
        std::fs::rename(&path, &renamed).expect("the same picture, renamed");
        assert!(matches!(
            of_with(&renamed, |_| panic!("no converter")),
            Preview::Picture(_)
        ));
    }

    #[test]
    fn a_large_picture_is_reduced_to_one_tile_and_keeps_its_shape() {
        let scratch = scratch("reduced");
        let path = a_picture(&scratch.path, "wide.png", 800, 200);
        let Preview::Picture(picture) = of_with(&path, |_| panic!("no converter")) else {
            panic!("a picture file has a picture preview");
        };
        assert_eq!((picture.width(), picture.height()), (THUMBNAIL, THUMBNAIL));
        let band = THUMBNAIL / 4;
        let top = (THUMBNAIL - band) / 2;
        assert_eq!(picture.pixel(THUMBNAIL / 2, top - 1) >> 24, 0);
        assert_eq!(picture.pixel(THUMBNAIL / 2, top) >> 24, 0xff);
        assert_eq!(picture.pixel(THUMBNAIL / 2, top + band - 1) >> 24, 0xff);
        assert_eq!(picture.pixel(THUMBNAIL / 2, top + band) >> 24, 0);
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
        assert_eq!(
            of_with(&scratch.join("huge.png"), |_| panic!("no converter")),
            Preview::Nothing
        );
    }

    #[test]
    fn text_that_starts_like_a_bitmap_is_quoted_rather_than_converted() {
        let scratch = scratch("bitmap-lookalike");
        scratch.write("note", "BM, said the note, and stopped.");
        assert_eq!(
            of_with(&scratch.join("note"), |_| panic!("no converter for text")),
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
            assert_eq!(
                of_with(&nested, |_| panic!("a secret was converted")),
                Preview::Withheld
            );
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
    fn a_film_previews_as_a_square_picture_of_its_first_frame() {
        let scratch = scratch("film");
        let path = a_film(&scratch.path);
        let Preview::Picture(picture) = of_with(&path, |file| {
            thumbnail_within(Path::new(CONVERTER), file, PATIENCE)
        }) else {
            panic!("a film has a picture preview");
        };
        assert_eq!(picture.width(), THUMBNAIL);
        assert_eq!(picture.height(), THUMBNAIL);
        assert_eq!(picture.pixel(THUMBNAIL / 2, 2) >> 24, 0, "the room above");
        assert_ne!(
            picture.pixel(THUMBNAIL / 2, THUMBNAIL / 2) >> 24,
            0,
            "and the picture itself"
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
    fn a_converter_that_wrote_nothing_usable_is_no_picture() {
        assert_eq!(picture_of(&[], 4, 4), None);
        assert_eq!(
            picture_of(&[0; 16], 4, 4),
            None,
            "four pixels is not sixteen"
        );
        assert!(picture_of(&[0; 64], 4, 4).is_some());
        assert_eq!(Picture::new(0, 0, Vec::new()), None);
    }

    #[test]
    fn a_missing_file_makes_no_picture() {
        let scratch = scratch("missing");
        assert_eq!(thumbnail(&scratch.path.join("not-created.png")), None);
    }

    #[test]
    fn the_threads_answer_what_they_are_asked_and_drop_what_is_stale() {
        let scratch = scratch("threads");
        scratch.write("notes.txt", "hello");
        let generation = Arc::new(AtomicU64::new(2));
        let stamp = super::Stamp::of(&crate::files::list(&scratch.path).unwrap()[0]);
        let jobs = Queue::new();
        jobs.push_all(vec![
            Job {
                stamp: stamp.clone(),
                generation: 1,
                look: false,
            },
            Job {
                stamp: stamp.clone(),
                generation: 2,
                look: false,
            },
        ]);
        jobs.close();
        let made: Arc<Mutex<Vec<Made>>> = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&made);
        run(&jobs, &generation, &move |answer| {
            collected.lock().expect("the collector").push(answer);
            true
        });
        let made = made.lock().expect("the collector");
        assert_eq!(made.len(), 1, "the stale job was never made");
        assert_eq!(made[0].preview, Preview::Lines(vec!["hello".to_owned()]));
        assert_eq!(made[0].generation, 2);
    }
}
