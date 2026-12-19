//! A painted frame as a picture somebody can look at.
//!
//! An app's paint tests hold the window's exact pixels, and a pixel test can
//! say a colour is where it should be. It cannot say that a label is clipped,
//! that a page runs below the window it opens in, that a glyph is missing from
//! the font, or that a sentence repeats a word. Those are found by looking,
//! and looking at a window used to need a VM lab or a throwaway test that
//! dumped raw bytes and a script that converted them.
//!
//! [`keep`] is the one convention instead. An app calls it from the test
//! helper its paint tests paint through, right after painting, and it writes
//! that frame as a PNG when the person running the tests asked for pictures by
//! naming a directory in `SEEDDESK_APP_FRAME_DIR`; otherwise it does nothing
//! at all:
//!
//! ```sh
//! make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/frames/calculator make -C apps/calculator unit'
//! ```
//!
//! Each file is named after the test that painted it,
//! `<test>-<n>-<width>x<height>@<scale>.png`: the test's path with `.` for
//! `::`, the frame's number within that test from `01`, and the window's
//! logical size and scale. A rerun replaces the files it paints again.
//! `scripts/cargo.sh` hands this one variable through its otherwise sanitized
//! environment for exactly this, and names a relative directory from the
//! checkout's root, because a test runs from its package's directory: the
//! frames above land in the worktree, which a Mutator chat reads, while a
//! `/tmp` named through `make focused` is the build sandbox's own and goes
//! with it. A gate never sets it:
//! its test jobs build every test's environment from a fixed list
//! (`scripts/test_job_rust.py`), so an acceptance run writes no picture.
//!
//! [`write`] is the same picture written to a path of the caller's choosing,
//! and [`encode`] the same picture as bytes.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The environment variable that names the directory frames are written to,
/// and turns [`keep`] from nothing into a written picture.
pub const DIRECTORY: &str = "SEEDDESK_APP_FRAME_DIR";

/// Encodes a Canvas/wl_shm buffer of little-endian premultiplied 0xAARRGGBB pixels into a
/// straight-alpha PNG.
/// Returns an error if the buffer is smaller than width * height * 4.
pub fn encode(bytes: &[u8], width: i32, height: i32) -> Result<Vec<u8>, String> {
    let (Ok(across), Ok(down)) = (u32::try_from(width), u32::try_from(height)) else {
        return Err(format!("a {width}x{height} frame has no pixels to write"));
    };
    let pixels = usize::try_from(u64::from(across) * u64::from(down))
        .map_err(|_| format!("a {width}x{height} frame is too large to write"))?;
    let frame = pixels
        .checked_mul(4)
        .and_then(|length| bytes.get(..length))
        .ok_or_else(|| {
            format!(
                "a {width}x{height} frame needs {} bytes, and its buffer holds {}",
                pixels.saturating_mul(4),
                bytes.len()
            )
        })?;
    let mut rgba = Vec::with_capacity(frame.len());
    for pixel in frame.as_chunks::<4>().0 {
        rgba.extend_from_slice(&straight(*pixel));
    }
    crate::png::encode(across, down, &rgba)
}

fn straight([blue, green, red, alpha]: [u8; 4]) -> [u8; 4] {
    if alpha == 0 {
        return [0, 0, 0, 0]; // theme-ratchet: content
    }
    let undo = |channel: u8| {
        let value = (u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha);
        u8::try_from(value).unwrap_or(u8::MAX)
    };
    [undo(red), undo(green), undo(blue), alpha]
}

pub fn write(bytes: &[u8], width: i32, height: i32, path: &Path) -> Result<(), String> {
    let file = encode(bytes, width, height)?;
    seeddesk_atomic_file::write(path, file)
        .map_err(|error| format!("{} could not be written: {error}", path.display()))
}

pub fn write_sidecar(path: &Path, bytes: Option<&[u8]>) -> Result<(), String> {
    match bytes {
        Some(data) => seeddesk_atomic_file::write(path, data)
            .map_err(|error| format!("{} could not be written: {error}", path.display())),
        None => {
            let _ = std::fs::remove_file(path);
            Ok(())
        }
    }
}

/// Saves the painted buffer (buffer pixels width/height, display scale) as a PNG when
/// SEEDDESK_APP_FRAME_DIR is set; otherwise a no-op.
/// Panics if the directory is not a whole path or writing fails so requested test pictures are
/// never silently omitted.
pub fn keep(bytes: &[u8], width: i32, height: i32, scale: i32) {
    let directory = std::env::var_os(DIRECTORY);
    let current = std::thread::current();
    if let Err(trouble) = keep_in(
        directory.as_deref(),
        current.name(),
        bytes,
        width,
        height,
        scale,
    ) {
        panic!("{trouble}");
    }
}

/// Every test's frames so far, by test, so that each one's are numbered from
/// one whichever others share its process.
static FRAMES: Mutex<BTreeMap<String, u32>> = Mutex::new(BTreeMap::new());

fn keep_in(
    directory: Option<&OsStr>,
    test: Option<&str>,
    bytes: &[u8],
    width: i32,
    height: i32,
    scale: i32,
) -> Result<Option<PathBuf>, String> {
    let Some(directory) = directory.filter(|directory| !directory.is_empty()) else {
        return Ok(None);
    };
    let directory = Path::new(directory);
    if !directory.is_absolute() {
        return Err(format!(
            "{DIRECTORY} is {}, which is not a whole path; a test runs from its package's \
             directory, so run it through scripts/cargo.sh, which names a relative directory \
             from the checkout's root, or name the directory from the root yourself",
            directory.display()
        ));
    }
    let test = test_name(test);
    let number = {
        let mut frames = FRAMES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = frames.entry(test.clone()).or_insert(0);
        *count += 1;
        *count
    };
    let scale = scale.max(1);
    let name = format!(
        "{test}-{number:02}-{}x{}@{scale}.png",
        width / scale,
        height / scale
    );
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("{} could not be made: {error}", directory.display()))?;
    let path = directory.join(name);
    write(bytes, width, height, &path)?;
    Ok(Some(path))
}

/// Derives the filename prefix from libtest's thread name (which equals the test path), falling
/// back to "frame" for "main" or unnamed threads.
fn test_name(thread: Option<&str>) -> String {
    let name = match thread {
        Some(name) if !name.is_empty() && name != "main" => name,
        _ => "frame",
    };
    name.replace("::", ".")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn painted(scale: i32) -> (Vec<u8>, i32, i32) {
        let (width, height) = (20 * scale, 10 * scale);
        (vec![255; (width * height * 4) as usize], width, height)
    }

    fn scratch(name: &str) -> PathBuf {
        crate::test_scratch_directory("frame-png", name)
    }

    #[test]
    fn a_buffer_shorter_than_its_frame_is_not_written() {
        let (bytes, width, height) = painted(1);
        assert!(encode(&bytes[..bytes.len() - 1], width, height).is_err());
        assert!(encode(&bytes, -1, height).is_err());
    }

    #[test]
    fn nothing_is_written_unless_a_directory_was_named() {
        let directory = scratch("unset");
        let (bytes, width, height) = painted(1);
        for unset in [None, Some(OsStr::new(""))] {
            let kept = keep_in(
                unset,
                Some("paint::tests::a_window"),
                &bytes,
                width,
                height,
                1,
            );
            assert_eq!(kept, Ok(None));
        }
        assert_eq!(
            std::fs::read_dir(&directory).expect("listed").count(),
            0,
            "and nothing appeared anywhere a test could see"
        );
        crate::remove_test_scratch(&directory);
    }

    #[test]
    fn each_frame_is_named_after_its_test_its_number_and_its_size() {
        let directory = scratch("named");
        let frames = directory.join("not yet made");
        let test = "paint::tests::each_frame_is_named";
        let (bytes, width, height) = painted(2);
        let first = keep_in(
            Some(frames.as_os_str()),
            Some(test),
            &bytes,
            width,
            height,
            2,
        )
        .expect("written")
        .expect("somewhere");
        let second = keep_in(
            Some(frames.as_os_str()),
            Some(test),
            &bytes,
            width,
            height,
            2,
        )
        .expect("written")
        .expect("somewhere");
        assert_eq!(
            first,
            frames.join("paint.tests.each_frame_is_named-01-20x10@2.png")
        );
        assert_eq!(
            second,
            frames.join("paint.tests.each_frame_is_named-02-20x10@2.png")
        );
        let file = std::fs::read(&first).expect("a picture on disk");
        assert_eq!(
            file,
            encode(&bytes, width, height).expect("the same picture")
        );
        crate::remove_test_scratch(&directory);
    }

    #[test]
    fn a_directory_that_is_not_a_whole_path_is_refused_by_name() {
        let (bytes, width, height) = painted(1);
        let refused = keep_in(Some(OsStr::new("frames")), None, &bytes, width, height, 1)
            .expect_err("a relative directory");
        assert!(refused.contains(DIRECTORY), "{refused}");
        assert!(refused.contains("whole path"), "{refused}");
    }

    #[test]
    fn a_frame_kept_outside_a_named_test_is_still_named() {
        assert_eq!(test_name(None), "frame");
        assert_eq!(test_name(Some("main")), "frame");
        assert_eq!(
            test_name(Some("layout::tests::a page/at 900x660")),
            "layout.tests.a_page_at_900x660"
        );
    }
}
