//! What the Mutator's tests paint, as pictures somebody can look at.
//!
//! A pixel test says a colour is where it should be. Only looking says that a
//! label is clipped, that a card runs off the window or that two controls
//! collide, and looking at the Mutator window used to need a VM lab. Its
//! tests already hold whole frames: [`HeadlessMutator::keep_frame`] keeps
//! what the real window presents, [`DeskFrame::keep`] keeps one frame a test
//! holds, and [`keep`] keeps a buffer a test painted by hand with the
//! production painters. Each does nothing at all until the person running
//! the tests names a directory for pictures in `SEEDDESK_APP_FRAME_DIR`, the
//! variable the repository apps' paint tests keep theirs by
//! (`seeddesk_app_commons::frame_png`):
//!
//! ```sh
//! make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/frames/mutator ./scripts/cargo.sh test -p seeddesk-mutator --all-features --bin seeddesk-mutator -- frontend::tests::headless::a_long_flake_hunt'
//! ```
//!
//! Each picture is named after the test that kept it and the label it was
//! kept under, with bounded readable prefixes and a digest of their exact
//! names, `<test>-<label>-<digest>.png`. A later picture under the same
//! label replaces the earlier one, as a rerun replaces them all.
//! `scripts/cargo.sh` hands the variable through its otherwise sanitized
//! environment and names a relative directory from the checkout's root, the
//! Rust test runtime keeps the directory writable inside the read-only
//! checkout, and the test seal carries both into a sealed test
//! (`seeddesk_test_seal::FRAME_DIRECTORY`). A gate never sets it: its test
//! jobs build every test's environment from a fixed list
//! (`scripts/test_job_rust.py`), so an acceptance run keeps no picture.
//!
//! The picture is opaque RGB (`seeddesk_core::png::encode_rgba`): the window
//! paints every pixel it presents opaque, so nothing of it is lost.
//!
//! [`HeadlessMutator::keep_frame`]: super::HeadlessMutator::keep_frame
//! [`DeskFrame::keep`]: super::DeskFrame::keep

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The environment variable that names the directory pictures are kept in,
/// and turns [`keep`] from nothing into a written picture.
pub(crate) const DIRECTORY: &str = "SEEDDESK_APP_FRAME_DIR";

/// Saves the first `height` rows of 4-byte BGRA `pixels` (`width` device pixels wide) under `label`
/// when `SEEDDESK_APP_FRAME_DIR` is set (no-op otherwise).
/// Panics if `SEEDDESK_APP_FRAME_DIR` is relative or unwritable so requested captures never fail
/// silently.
pub(crate) fn keep(label: &str, pixels: &[u8], width: u32, height: u32) -> Option<PathBuf> {
    let directory = std::env::var_os(DIRECTORY);
    let current = std::thread::current();
    keep_in(
        directory.as_deref(),
        current.name(),
        label,
        pixels,
        width,
        height,
    )
    .unwrap_or_else(|trouble| panic!("{trouble}"))
}

pub(super) fn keep_in(
    directory: Option<&OsStr>,
    test: Option<&str>,
    label: &str,
    pixels: &[u8],
    width: u32,
    height: u32,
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
    let length = usize::try_from(u64::from(width) * u64::from(height) * 4)
        .map_err(|_| format!("a {width}x{height} picture is too large to keep"))?;
    let frame = pixels.get(..length).ok_or_else(|| {
        format!(
            "a {width}x{height} picture needs {length} bytes, and its buffer holds {}",
            pixels.len()
        )
    })?;
    let rgba = frame
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[blue, green, red, alpha]| [red, green, blue, alpha])
        .collect::<Vec<_>>();
    let picture = seeddesk_core::png::encode_rgba(width, height, &rgba)
        .map_err(|error| format!("the picture {label} could not be made: {error:#}"))?;
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("{} could not be made: {error}", directory.display()))?;
    let path = directory.join(file_name(test, label));
    seeddesk_atomic_file::write(&path, picture)
        .map_err(|error| format!("{} could not be written: {error}", path.display()))?;
    Ok(Some(path))
}

/// Write or retire the `.trusted-mask` sidecar beside a kept Mutator picture.
pub(crate) fn keep_trusted_mask(png_path: &Path, width: u32, height: u32, trusted: &[u8]) {
    let mask_path = seeddesk_ui::appearance::theme::probe::trusted_mask_path(png_path);
    match seeddesk_ui::appearance::theme::probe::encode_trusted_mask(width, height, trusted) {
        Some(mask) => seeddesk_atomic_file::write(&mask_path, mask).unwrap_or_else(|error| {
            panic!("{} could not be written: {error}", mask_path.display())
        }),
        None => remove_trusted_mask(png_path),
    }
}

pub(crate) fn remove_trusted_mask(png_path: &Path) {
    let mask_path = seeddesk_ui::appearance::theme::probe::trusted_mask_path(png_path);
    let _ = std::fs::remove_file(mask_path);
}

/// `<test>-<label>-<digest>.png`. libtest names each test's thread after the test's
/// path, which is the one thing every test already has; a picture kept from
/// anywhere else is just a frame.
fn file_name(test: Option<&str>, label: &str) -> String {
    seeddesk_test_seal::frame_file_name(test, label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::headless::HeadlessMutator;

    #[test]
    fn a_kept_frame_reads_back_as_the_pixels_the_window_presented() {
        seeddesk_test_seal::seal_test!();
        let mut headless = HeadlessMutator::open();
        headless.focus();
        // A panel over the window, so the picture holds text, controls and
        // the sidebar rather than one background colour.
        headless.turn_on_maintainer_mode();
        headless.click_area(crate::flake_hunt_button_area(
            headless.mutator.sidebar_width,
            headless.mutator.height,
        ));
        headless.settle_filesystem();
        assert!(headless.mutator.flake_hunt.is_some());
        headless.draw();
        let frame = headless.window_frame();

        let scratch = tempfile::tempdir().expect("a scratch directory");
        let pictures = scratch.path().join("not yet made");
        let test = std::thread::current();
        let kept = keep_in(
            Some(pictures.as_os_str()),
            test.name(),
            "flake hunt",
            frame.bgra(),
            frame.width,
            frame.height,
        )
        .expect("the picture is written")
        .expect("where it was asked for");
        assert_eq!(kept, pictures.join(file_name(test.name(), "flake hunt")));

        let file = std::fs::read(&kept).expect("the picture is on disk");
        let read = seeddesk_core::icon::decode_png_with_max_pixels(&file, 1 << 24)
            .expect("and reads as a PNG");
        assert_eq!((read.width, read.height), (frame.width, frame.height));
        let mut colours = std::collections::BTreeSet::new();
        for y in 0..frame.height {
            for x in 0..frame.width {
                let [red, green, blue, alpha] = read.pixels[(y * frame.width + x) as usize];
                let presented = frame.pixel(x, y);
                assert_eq!(
                    (crate::Color(red, green, blue), alpha),
                    presented,
                    "pixel ({x}, {y}) of the picture is the one the window presented"
                );
                colours.insert((red, green, blue));
            }
        }
        assert!(
            colours.len() > 16,
            "the picture holds a painted window, not a blank one: {} colours",
            colours.len()
        );
    }

    #[test]
    fn nothing_is_kept_unless_a_whole_directory_was_named() {
        let pixels = [0x10, 0x20, 0x30, 0xff].repeat(6);
        for unnamed in [None, Some(OsStr::new(""))] {
            assert_eq!(
                keep_in(unnamed, Some("a::test"), "label", &pixels, 3, 2),
                Ok(None)
            );
        }
        let refused = keep_in(
            Some(OsStr::new(".artifacts/frames")),
            Some("a::test"),
            "label",
            &pixels,
            3,
            2,
        )
        .expect_err("a relative directory");
        assert!(refused.contains(DIRECTORY), "{refused}");
        assert!(refused.contains("whole path"), "{refused}");
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let short = keep_in(
            Some(scratch.path().as_os_str()),
            Some("a::test"),
            "label",
            &pixels,
            3,
            3,
        )
        .expect_err("a buffer shorter than its picture");
        assert!(short.contains("36 bytes"), "{short}");
        assert_eq!(
            std::fs::read_dir(scratch.path()).expect("listed").count(),
            0,
            "and nothing was written"
        );
    }

    #[test]
    fn a_picture_is_named_after_its_test_and_its_label() {
        assert!(file_name(Some("frontend::tests::a_panel"), "open/wide 900")
            .starts_with("frontend.tests.a_panel-open_wide_900-"));
        assert_eq!(file_name(None, "card"), file_name(Some("main"), "card"));
    }
}
