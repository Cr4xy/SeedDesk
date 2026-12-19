//! The broker retains the Print frame until written by a tracked helper into a hidden private file,
//! then links it under user-dirs Pictures/Screenshots so partial writes stay hidden and taken names
//! are never overwritten. Telling the desktop the path and thumbnail for the edit notice is
//! best-effort and does not affect save status.

use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions, Permissions},
    io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// Must match PICTURE_SAVER_ARGUMENT in the desktop registry.
pub const ARGUMENT: &str = "--seeddesk-save-picture";

/// The request this helper sends, and the service the desktop routes it by.
pub const SERVICE: &str = "picture_save";
pub const VERSION: u32 = 1;

const FOLDER: &str = "Screenshots";
/// How long the desktop may take to have the picture written. Encoding even a
/// picture of several large displays takes a fraction of this.
const WRITE_WAIT: Duration = Duration::from_secs(60);
const NAME_WAIT: Duration = Duration::from_secs(10);
/// The longest edge of the thumbnail the desktop is sent: the edge of the
/// picture a notification shows beside its words.
const THUMBNAIL_EDGE: u32 = 32;
/// A picture file larger than this is announced without a thumbnail rather
/// than read whole to make one.
const MAX_THUMBNAIL_SOURCE_BYTES: u64 = 256 * 1024 * 1024;
/// Guards against a damaged or replaced PNG header allocating rows as wide as claimed. Bound is 4x
/// the common 16,384-pixel GPU framebuffer edge (65,536) and 0.25 gigapixels.
const MAX_THUMBNAIL_SOURCE: seeddesk_core::icon::PngLimits = seeddesk_core::icon::PngLimits {
    max_edge: 65_536,
    max_pixels: 256 * 1024 * 1024,
};
const MAX_NAME_ATTEMPTS: u32 = 99;
const MAX_STEM_BYTES: usize = 160;

/// Saves one picture under the name `stem` asks for, and reports nothing but
/// whether it did: the desktop learns that from this process's exit.
pub fn run(arguments: &[OsString]) -> Result<()> {
    let [stem] = arguments else {
        bail!("expected exactly one picture name");
    };
    let stem = stem.to_str().context("the picture name is not text")?;
    ensure!(
        valid_stem(stem),
        "the picture name is not a plain file name"
    );
    let home = PathBuf::from(std::env::var_os("HOME").context("no home folder")?);
    let folder = pictures_folder(&home).join(FOLDER);
    let mode = seeddesk_core::file_mode::ordinary().context("read the file-creation mask")?;
    fs::create_dir_all(&folder).context("create the Screenshots folder")?;
    let (file, private) = private_file(&folder)?;
    let written = ask_for_picture(&file);
    let saved = written.and_then(|()| publish(&file, &private, &folder, stem, mode));
    // The private name goes either way: on success the picture now has its
    // own, and on failure there is nothing worth keeping.
    let _ = fs::remove_file(&private);
    let saved = saved?;
    // The picture is saved: a desktop that cannot be told so only misses the
    // notice offering to edit it, so this exit still says it was saved.
    if let Err(error) = report_name(&saved) {
        eprintln!("picture_name_unreported error={error:#}");
    }
    Ok(())
}

pub fn pictures_folder(home: &Path) -> PathBuf {
    let configuration = seeddesk_core::base_directories::Home::Config.below(home);
    let document = fs::read_to_string(configuration.join("user-dirs.dirs")).unwrap_or_default();
    pictures_folder_in(home, &document)
}

fn pictures_folder_in(home: &Path, document: &str) -> PathBuf {
    seeddesk_core::base_directories::user_dir_in(home, document, "XDG_PICTURES_DIR")
        .filter(|path| path != home)
        .unwrap_or_else(|| home.join("Pictures"))
}

pub fn valid_stem(stem: &str) -> bool {
    !stem.is_empty()
        && stem.len() <= MAX_STEM_BYTES
        && !stem.starts_with('.')
        && !stem
            .chars()
            .any(|character| character == '/' || character.is_control())
}

/// A fresh, empty, owner-only file under a hidden name: the only kind of
/// destination the broker writes a picture into.
fn private_file(folder: &Path) -> Result<(File, PathBuf)> {
    for _ in 0..8 {
        let private = folder.join(format!(
            ".seeddesk-picture-{}.png",
            uuid::Uuid::new_v4().simple()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&private)
        {
            Ok(file) => {
                // The mode asked for above is narrowed by the umask, never
                // widened; the broker requires exactly owner read and write.
                file.set_permissions(Permissions::from_mode(0o600))?;
                return Ok((file, private));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("create the picture file"),
        }
    }
    bail!("no free private picture name")
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    saved: bool,
}

fn ask_for_picture(file: &File) -> Result<()> {
    use std::os::fd::AsFd;
    let body = serde_json::to_vec(&serde_json::json!({ "service": SERVICE, "version": VERSION }))?;
    let descriptor = file.as_fd().try_clone_to_owned()?;
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    let answer = seeddesk_core::desktop_service::call(
        &seeddesk_core::desktop_service::socket_path(uid),
        &body,
        Some(&descriptor),
        None,
        WRITE_WAIT,
    )
    .context("ask the desktop for the picture")?;
    let answer: Answer = serde_json::from_slice(&answer).context("read the desktop's answer")?;
    ensure!(answer.saved, "the desktop could not write the picture");
    Ok(())
}

/// Tells the desktop where the picture went, with a thumbnail when one could
/// be made. The desktop's answer changes nothing here.
fn report_name(saved: &Path) -> Result<()> {
    let path = saved.to_str().context("the picture's path is not text")?;
    let thumbnail = match thumbnail(saved) {
        Ok(thumbnail) => Some(thumbnail),
        Err(error) => {
            eprintln!("picture_thumbnail_unavailable error={error:#}");
            None
        }
    };
    let body = serde_json::to_vec(&serde_json::json!({
        "service": SERVICE,
        "version": VERSION,
        "named": path,
        "thumbnail": thumbnail.map(|picture| serde_json::json!({
            "width": picture.width,
            "height": picture.height,
            "pixels": picture.pixels,
        })),
    }))?;
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    seeddesk_core::desktop_service::call(
        &seeddesk_core::desktop_service::socket_path(uid),
        &body,
        None,
        None,
        NAME_WAIT,
    )
    .context("tell the desktop where the picture went")?;
    Ok(())
}

/// The saved picture made small enough to stand beside a notification's
/// words, read a row at a time so the whole picture is never expanded.
fn thumbnail(saved: &Path) -> Result<seeddesk_core::icon::Bitmap> {
    let length = fs::metadata(saved)?.len();
    ensure!(
        length <= MAX_THUMBNAIL_SOURCE_BYTES,
        "the picture is too large to make a thumbnail of"
    );
    shrink_png(&fs::read(saved)?, THUMBNAIL_EDGE)
}

fn shrink_png(bytes: &[u8], edge: u32) -> Result<seeddesk_core::icon::Bitmap> {
    let mut sums: Vec<[u64; 5]> = Vec::new();
    let mut size = (0, 0);
    let (width, height) = seeddesk_core::icon::decode_png_rows(
        bytes,
        MAX_THUMBNAIL_SOURCE,
        |width, height, y, row| {
            if sums.is_empty() {
                size = shrunk_size(width, height, edge);
                sums = vec![[0; 5]; size.0 as usize * size.1 as usize];
            }
            let target_y = (u64::from(y) * u64::from(size.1) / u64::from(height)) as usize;
            for (x, pixel) in row.iter().enumerate() {
                let target_x = (x as u64 * u64::from(size.0) / u64::from(width)) as usize;
                let sum = &mut sums[target_y * size.0 as usize + target_x];
                // Colours are weighted by how opaque they are, so a
                // transparent pixel lends the average none of its colour.
                let alpha = u64::from(pixel[3]);
                for channel in 0..3 {
                    sum[channel] += u64::from(pixel[channel]) * alpha;
                }
                sum[3] += alpha;
                sum[4] += 1;
            }
            Ok(())
        },
    )?;
    ensure!(width > 0 && height > 0, "the picture is empty");
    Ok(seeddesk_core::icon::Bitmap {
        width: size.0,
        height: size.1,
        pixels: sums
            .iter()
            .map(|sum| {
                let colour = |channel: usize| {
                    sum[channel]
                        .checked_div(sum[3])
                        .map_or(0, |value| value as u8)
                };
                let alpha = sum[3].checked_div(sum[4]).map_or(0, |value| value as u8);
                [colour(0), colour(1), colour(2), alpha]
            })
            .collect(),
    })
}

fn shrunk_size(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= edge {
        return (width, height);
    }
    let scale = |side: u32| {
        ((u64::from(side) * u64::from(edge) + u64::from(longest) / 2) / u64::from(longest)).max(1)
            as u32
    };
    (scale(width), scale(height))
}

/// Gives the written picture its visible name: `stem.png`, or the first free
/// `stem-N.png`, with `mode` in place of the private one the broker wrote
/// into. A link fails rather than replacing a file already there.
fn publish(file: &File, private: &Path, folder: &Path, stem: &str, mode: u32) -> Result<PathBuf> {
    ensure!(
        file.metadata()?.len() > 0,
        "the desktop wrote nothing into the picture"
    );
    file.set_permissions(Permissions::from_mode(mode))?;
    file.sync_all().context("flush the picture")?;
    for attempt in 1..=MAX_NAME_ATTEMPTS {
        let target = folder.join(picture_name(stem, attempt));
        match fs::hard_link(private, &target) {
            Ok(()) => {
                File::open(folder)?.sync_all()?;
                return Ok(target);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("name the picture"),
        }
    }
    bail!("every picture name for this moment is taken")
}

fn picture_name(stem: &str, attempt: u32) -> String {
    if attempt == 1 {
        format!("{stem}.png")
    } else {
        format!("{stem}-{attempt}.png")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_follow_the_configured_folder() {
        let home = Path::new("/home/someone");
        assert_eq!(
            pictures_folder_in(home, "XDG_PICTURES_DIR=\"$HOME/Bilder\"\n"),
            home.join("Bilder")
        );
        assert_eq!(pictures_folder_in(home, ""), home.join("Pictures"));
        assert_eq!(
            pictures_folder_in(home, "XDG_PICTURES_DIR=\"$HOME/\"\n"),
            home.join("Pictures"),
            "a folder that is the home itself is not a pictures folder"
        );
    }

    #[test]
    fn only_a_plain_visible_name_is_asked_for() {
        assert!(valid_stem("SeedDesk-2026-10-23-010203"));
        for bad in [
            "",
            ".hidden",
            "a/b",
            "line\nbreak",
            &"x".repeat(MAX_STEM_BYTES + 1),
        ] {
            assert!(!valid_stem(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_taken_name_is_never_replaced() {
        // A saved picture is as private as the person's umask makes any save.
        for (umask, expected) in [(0o022, 0o644), (0o077, 0o600)] {
            let folder = tempfile::tempdir().unwrap();
            seeddesk_atomic_file::write(folder.path().join("shot.png"), b"earlier").unwrap();
            let (mut file, private) = private_file(folder.path()).unwrap();
            assert_eq!(
                fs::metadata(&private).unwrap().permissions().mode() & 0o777,
                0o600
            );
            io::Write::write_all(&mut file, b"picture").unwrap();
            let mode = seeddesk_core::file_mode::ordinary_under(umask);
            let saved = publish(&file, &private, folder.path(), "shot", mode).unwrap();
            assert_eq!(saved, folder.path().join("shot-2.png"));
            assert_eq!(
                fs::read(folder.path().join("shot.png")).unwrap(),
                b"earlier"
            );
            assert_eq!(fs::read(&saved).unwrap(), b"picture");
            assert_eq!(
                fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
                expected,
                "umask {umask:03o}"
            );
        }
    }

    #[test]
    fn a_thumbnail_keeps_the_pictures_shape_and_averages_its_colours() {
        assert_eq!(shrunk_size(1920, 1080, 32), (32, 18));
        assert_eq!(shrunk_size(1080, 1920, 32), (18, 32));
        assert_eq!(
            shrunk_size(4000, 10, 32),
            (32, 1),
            "never thinner than a pixel"
        );
        assert_eq!(
            shrunk_size(20, 10, 32),
            (20, 10),
            "a small picture stays as it is"
        );

        let mut pixels = Vec::new();
        for _ in 0..32 {
            for x in 0..64 {
                pixels.extend_from_slice(match x {
                    0 => &[0, 255, 0, 255],
                    1..32 => &[255, 0, 0, 255],
                    _ => &[0, 0, 255, 255],
                });
            }
        }
        let png = seeddesk_core::png::encode_rgba(64, 32, &pixels).unwrap();
        let thumbnail = shrink_png(&png, 32).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (32, 16));
        assert_eq!(thumbnail.pixels.len(), 32 * 16);
        // Each thumbnail pixel is two columns of the picture: the first holds
        // the green column and a red one, the rest are wholly one colour.
        assert_eq!(thumbnail.pixels[0], [127, 127, 0, 255]);
        assert_eq!(thumbnail.pixels[1], [255, 0, 0, 255]);
        assert_eq!(thumbnail.pixels[31], [0, 0, 255, 255]);
        assert_eq!(thumbnail.pixels[32 * 15 + 16], [0, 0, 255, 255]);
    }

    #[test]
    fn a_file_that_is_no_picture_gets_no_thumbnail() {
        assert!(shrink_png(b"not a picture", 32).is_err());
    }

    #[test]
    fn an_empty_picture_is_not_given_a_name() {
        let folder = tempfile::tempdir().unwrap();
        let (file, private) = private_file(folder.path()).unwrap();
        assert!(publish(&file, &private, folder.path(), "shot", 0o644).is_err());
        assert!(!folder.path().join("shot.png").exists());
    }
}
