//! Generates content-hashed Xcursor themes for apps (e.g. Chromium, Steam) that load cursor files
//! directly and only reload on theme-name change.
use super::*;
use seeddesk_ui::appearance::theme::icons::CursorPack;
use std::sync::Mutex;

/// Nominal sizes in device pixels: whole multiples of X_CURSOR_SIZE so X servers scale cleanly
/// without resampling, plus 32 and 64 as toolkit fallback defaults.
pub(super) const X_CURSOR_THEME_SIZES: [u32; 6] = [24, 32, 48, 64, 72, 96];

pub(super) const X_CURSOR_THEME_PREFIX: &str = "SeedDesk-";

/// What a theme being written is called until it is complete. One left by an
/// installation that never finished is removed by the next.
const X_CURSOR_THEME_SCRATCH_PREFIX: &str = ".seeddesk-cursor-theme-";

/// The line that marks a theme directory as one this desktop wrote, and
/// therefore one it may remove once it stops publishing that theme. A theme
/// is only ever removed when both its name and this line say it is ours.
const X_CURSOR_THEME_MARKER: &str = "X-SeedDesk-Generated=true";

/// First name per row is the CSS/cursor-shape name; remaining names are legacy X11/core font
/// aliases matching SeedDesk's X server cursor translations.
pub(super) const X_CURSOR_NAMES: &[(PointerCursor, &[&str])] = &[
    (
        PointerCursor::Default,
        &[
            "default",
            "left_ptr",
            "arrow",
            "top_left_arrow",
            "left_arrow",
            "center_ptr",
            "right_ptr",
        ],
    ),
    (
        PointerCursor::ContextMenu,
        &["context-menu", "context_menu"],
    ),
    (
        PointerCursor::Help,
        &["help", "left_ptr_help", "question_arrow", "whats_this"],
    ),
    (
        PointerCursor::Pointer,
        &["pointer", "hand", "hand1", "hand2", "link", "pointing_hand"],
    ),
    (
        PointerCursor::Progress,
        &["progress", "left_ptr_watch", "half-busy"],
    ),
    (PointerCursor::Wait, &["wait", "watch", "clock"]),
    (PointerCursor::Cell, &["cell"]),
    (
        PointerCursor::Crosshair,
        &["crosshair", "cross", "plus", "target", "tcross"],
    ),
    (PointerCursor::Text, &["text", "ibeam", "xterm"]),
    (
        PointerCursor::VerticalText,
        &["vertical-text", "vertical_text"],
    ),
    (PointerCursor::Alias, &["alias", "dnd-link", "dnd_link"]),
    (PointerCursor::Copy, &["copy", "dnd-copy", "dnd_copy"]),
    (
        PointerCursor::Move,
        &[
            "move", "dnd-move", "dnd_move", "fleur", "size_all", "size-all",
        ],
    ),
    (
        PointerCursor::NoDrop,
        &[
            "no-drop",
            "no_drop",
            "dnd-none",
            "dnd_none",
            "dnd_no_drop",
            "dnd-no-drop",
        ],
    ),
    (
        PointerCursor::NotAllowed,
        &["not-allowed", "not_allowed", "crossed_circle", "forbidden"],
    ),
    (
        PointerCursor::Grab,
        &["grab", "openhand", "open_hand", "open-hand"],
    ),
    (
        PointerCursor::Grabbing,
        &["grabbing", "closedhand", "closed_hand", "closed-hand"],
    ),
    (
        PointerCursor::EResize,
        &["e-resize", "e_resize", "right_side", "right_tee"],
    ),
    (
        PointerCursor::NResize,
        &["n-resize", "n_resize", "top_side", "top_tee"],
    ),
    (
        PointerCursor::NeResize,
        &["ne-resize", "ne_resize", "top_right_corner", "ur_angle"],
    ),
    (
        PointerCursor::NwResize,
        &["nw-resize", "nw_resize", "top_left_corner", "ul_angle"],
    ),
    (
        PointerCursor::SResize,
        &["s-resize", "s_resize", "bottom_side", "bottom_tee"],
    ),
    (
        PointerCursor::SeResize,
        &["se-resize", "se_resize", "bottom_right_corner", "lr_angle"],
    ),
    (
        PointerCursor::SwResize,
        &["sw-resize", "sw_resize", "bottom_left_corner", "ll_angle"],
    ),
    (
        PointerCursor::WResize,
        &["w-resize", "w_resize", "left_side", "left_tee"],
    ),
    (
        PointerCursor::EwResize,
        &[
            "ew-resize",
            "ew_resize",
            "h_double_arrow",
            "sb_h_double_arrow",
            "size-hor",
            "size_hor",
            "split_h",
        ],
    ),
    (
        PointerCursor::NsResize,
        &[
            "ns-resize",
            "ns_resize",
            "double_arrow",
            "sb_v_double_arrow",
            "size-ver",
            "size_ver",
            "split_v",
            "v_double_arrow",
        ],
    ),
    (
        PointerCursor::NeswResize,
        &[
            "nesw-resize",
            "nesw_resize",
            "fd_double_arrow",
            "size_bdiag",
        ],
    ),
    (
        PointerCursor::NwseResize,
        &[
            "nwse-resize",
            "nwse_resize",
            "bd_double_arrow",
            "size_fdiag",
        ],
    ),
    (PointerCursor::ColResize, &["col-resize", "col_resize"]),
    (PointerCursor::RowResize, &["row-resize", "row_resize"]),
    (
        PointerCursor::AllScroll,
        &["all-scroll", "all_scroll", "sizing"],
    ),
    (PointerCursor::ZoomIn, &["zoom-in", "zoom_in"]),
    (PointerCursor::ZoomOut, &["zoom-out", "zoom_out"]),
    (PointerCursor::DndAsk, &["dnd-ask", "dnd_ask"]),
    (PointerCursor::AllResize, &["all-resize", "all_resize"]),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct XCursorImage {
    /// The size a toolkit asks for to be given this image.
    pub(super) nominal: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) hotspot: (u32, u32),
    /// Premultiplied ARGB rows top-to-bottom (alpha in high byte), per Xcursor format.
    pub(super) pixels: Vec<u32>,
}

/// Samples desktop ink_runs at nominal / X_CURSOR_SIZE device pixels so 24 matches 100% scale and
/// 48 matches 200% scale.
#[cfg(test)]
pub(super) fn x_cursor_image(cursor: PointerCursor, nominal: u32) -> XCursorImage {
    x_cursor_image_in(cursor, nominal, PointerLook::current())
}

#[cfg(test)]
pub(super) fn x_cursor_image_in(
    cursor: PointerCursor,
    nominal: u32,
    look: PointerLook,
) -> XCursorImage {
    x_cursor_image_in_pack(cursor, nominal, look, None)
}

pub(super) fn x_cursor_image_in_pack(
    cursor: PointerCursor,
    nominal: u32,
    look: PointerLook,
    pack: Option<&CursorPack>,
) -> XCursorImage {
    let sampled = nominal as f32 / X_CURSOR_SIZE as f32;
    let runs = ink_runs_in(
        cursor_ink_with_pack(cursor, look.shapes, pack),
        sampled,
        look,
    );
    // The hotspot is device pixel (0, 0), and it is inside the image even
    // where the drawing lies wholly to one side of it.
    let (left, top, right, bottom) = runs.iter().fold((0, 0, 1, 1), |bounds, run| {
        (
            bounds.0.min(run.x),
            bounds.1.min(run.y),
            bounds.2.max(run.x + run.width),
            bounds.3.max(run.y + run.height),
        )
    });
    let width = usize::try_from(right - left).expect("a cursor image has a width");
    let height = usize::try_from(bottom - top).expect("a cursor image has a height");
    let mut pixels = vec![0; width * height];
    for run in &runs {
        let [red, green, blue, alpha] = run.sample;
        let argb = u32::from_be_bytes([alpha, red, green, blue]);
        for y in run.y..run.y + run.height {
            let row = usize::try_from(y - top).expect("a run lies inside its image") * width;
            for x in run.x..run.x + run.width {
                pixels[row + usize::try_from(x - left).expect("a run lies inside its image")] =
                    argb;
            }
        }
    }
    let whole = |value: i32| u32::try_from(value).expect("a cursor image is bounded");
    XCursorImage {
        nominal,
        width: whole(right - left),
        height: whole(bottom - top),
        hotspot: (whole(-left), whole(-top)),
        pixels,
    }
}

const XCURSOR_MAGIC: &[u8; 4] = b"Xcur";
const XCURSOR_FILE_HEADER_BYTES: u32 = 16;
const XCURSOR_FILE_VERSION: u32 = 0x0001_0000;
const XCURSOR_TOC_ENTRY_BYTES: u32 = 12;
const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;
const XCURSOR_IMAGE_HEADER_BYTES: u32 = 36;
const XCURSOR_IMAGE_VERSION: u32 = 1;

/// The Xcursor file holding `images`, every number little-endian: a header,
/// a table of contents naming each image's nominal size and where it starts,
/// and the images, each a header and its still pixels.
pub(super) fn xcursor_file(images: &[XCursorImage]) -> Vec<u8> {
    let count = u32::try_from(images.len()).expect("a cursor has a handful of images");
    let mut file = Vec::new();
    let word = |file: &mut Vec<u8>, value: u32| file.extend_from_slice(&value.to_le_bytes());
    file.extend_from_slice(XCURSOR_MAGIC);
    word(&mut file, XCURSOR_FILE_HEADER_BYTES);
    word(&mut file, XCURSOR_FILE_VERSION);
    word(&mut file, count);
    let mut position = XCURSOR_FILE_HEADER_BYTES + count * XCURSOR_TOC_ENTRY_BYTES;
    for image in images {
        word(&mut file, XCURSOR_IMAGE_TYPE);
        word(&mut file, image.nominal);
        word(&mut file, position);
        position += XCURSOR_IMAGE_HEADER_BYTES + 4 * image.width * image.height;
    }
    for image in images {
        for value in [
            XCURSOR_IMAGE_HEADER_BYTES,
            XCURSOR_IMAGE_TYPE,
            image.nominal,
            XCURSOR_IMAGE_VERSION,
            image.width,
            image.height,
            image.hotspot.0,
            image.hotspot.1,
            // A still image: no delay before a next frame.
            0,
        ] {
            word(&mut file, value);
        }
        for &pixel in &image.pixels {
            word(&mut file, pixel);
        }
    }
    file
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct XCursorTheme {
    /// The directory name, which is also the name every X server is told.
    pub(super) name: String,
    pub(super) files: BTreeMap<&'static str, Vec<u8>>,
    pub(super) links: BTreeMap<&'static str, &'static str>,
}

/// The theme's `index.theme`. Toolkits read only the name from it; the marker
/// is what lets a later desktop recognise the directory as one of its own.
pub(super) const X_CURSOR_THEME_INDEX: &str = concat!(
    "[Icon Theme]\n",
    "Name=SeedDesk\n",
    "Comment=The pointer SeedDesk draws, for X11 programs that load their own cursors\n",
    "X-SeedDesk-Generated=true\n",
);

#[cfg(test)]
pub(super) fn x_cursor_theme() -> XCursorTheme {
    x_cursor_theme_for(PointerLook::current())
}

/// Draws every cursor at X_CURSOR_THEME_SIZES; identical drawings (such as symmetric resize
/// cursors) and row aliases are stored once and symlinked.
#[cfg(test)]
pub(super) fn x_cursor_theme_for(look: PointerLook) -> XCursorTheme {
    x_cursor_theme_for_pack(look, None)
}

pub(super) fn x_cursor_theme_for_pack(
    look: PointerLook,
    pack: Option<&CursorPack>,
) -> XCursorTheme {
    let mut files: BTreeMap<&'static str, Vec<u8>> = BTreeMap::new();
    let mut links = BTreeMap::new();
    for &(cursor, names) in X_CURSOR_NAMES {
        let images: Vec<_> = X_CURSOR_THEME_SIZES
            .iter()
            .map(|&nominal| x_cursor_image_in_pack(cursor, nominal, look, pack))
            .collect();
        let bytes = xcursor_file(&images);
        let stored = match files.iter().find(|(_, file)| **file == bytes) {
            Some((&name, _)) => {
                links.insert(names[0], name);
                name
            }
            None => {
                files.insert(names[0], bytes);
                names[0]
            }
        };
        for &alias in &names[1..] {
            links.insert(alias, stored);
        }
    }
    let name = x_cursor_theme_name(&files, &links);
    XCursorTheme { name, files, links }
}

/// X_CURSOR_THEME_PREFIX plus an FNV-1a digest of all files and links so identical pointers share a
/// name; content identity only, not cryptographic.
fn x_cursor_theme_name(
    files: &BTreeMap<&'static str, Vec<u8>>,
    links: &BTreeMap<&'static str, &'static str>,
) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut digest = OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &byte in bytes {
            digest = (digest ^ u64::from(byte)).wrapping_mul(PRIME);
        }
    };
    feed(X_CURSOR_THEME_INDEX.as_bytes());
    for (name, bytes) in files {
        feed(name.as_bytes());
        feed(&[0]);
        feed(&(bytes.len() as u64).to_le_bytes());
        feed(bytes);
    }
    for (name, target) in links {
        feed(name.as_bytes());
        feed(&[0]);
        feed(target.as_bytes());
        feed(&[0]);
    }
    format!("{X_CURSOR_THEME_PREFIX}{digest:016x}")
}

fn generated_theme_name(name: &str) -> bool {
    name.strip_prefix(X_CURSOR_THEME_PREFIX)
        .is_some_and(|digest| {
            digest.len() == 16
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

/// Use literal ~/.local/share/icons (not XDG_DATA_HOME or /usr/share): process starts with empty
/// env, and Steam/Flatpak containers share home.
pub(super) fn x_cursor_theme_directory(home: &Path) -> PathBuf {
    home.join(".local/share/icons")
}

/// Installs theme atomically via a scratch rename so toolkits never see partial files, and retires
/// older SeedDesk themes (safe because the broker stops prior generations before handoff).
pub(super) fn install_x_cursor_theme(icons: &Path, theme: &XCursorTheme) -> io::Result<usize> {
    fs::create_dir_all(icons)?;
    let target = icons.join(&theme.name);
    if !x_cursor_theme_installed(&target, theme) {
        if fs::symlink_metadata(&target).is_ok() {
            // A directory of our own name that lost some of its files.
            fs::remove_dir_all(&target)?;
        }
        let scratch = tempfile::Builder::new()
            .prefix(X_CURSOR_THEME_SCRATCH_PREFIX)
            .tempdir_in(icons)?;
        // tempdir defaults to 0700; make theme dir 0755 before renaming.
        fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o755))?;
        let cursors = scratch.path().join("cursors");
        fs::create_dir(&cursors)?;
        for (name, bytes) in &theme.files {
            seeddesk_atomic_file::write(cursors.join(name), bytes)?;
        }
        for (name, stored) in &theme.links {
            std::os::unix::fs::symlink(stored, cursors.join(name))?;
        }
        seeddesk_atomic_file::write(scratch.path().join("index.theme"), X_CURSOR_THEME_INDEX)?;
        fs::rename(scratch.keep(), &target)?;
    }
    let mut retired = 0;
    for entry in fs::read_dir(icons)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let ours = name != theme.name
            && generated_theme_name(&name)
            && entry.file_type()?.is_dir()
            && fs::read_to_string(entry.path().join("index.theme"))
                .is_ok_and(|index| index.lines().any(|line| line == X_CURSOR_THEME_MARKER));
        let scratch =
            name.starts_with(X_CURSOR_THEME_SCRATCH_PREFIX) && entry.file_type()?.is_dir();
        if ours || scratch {
            fs::remove_dir_all(entry.path())?;
            retired += usize::from(ours);
        }
    }
    Ok(retired)
}

fn x_cursor_theme_installed(target: &Path, theme: &XCursorTheme) -> bool {
    let cursors = target.join("cursors");
    fs::read_to_string(target.join("index.theme")).is_ok_and(|index| index == X_CURSOR_THEME_INDEX)
        && theme.files.iter().all(|(name, bytes)| {
            fs::symlink_metadata(cursors.join(name))
                .is_ok_and(|file| file.is_file() && file.len() == bytes.len() as u64)
        })
        && theme.links.iter().all(|(name, stored)| {
            fs::read_link(cursors.join(name)).is_ok_and(|link| link == Path::new(stored))
        })
}

const X_CURSOR_THEME_NICE: libc::c_int = 10;

#[derive(Default)]
struct XCursorThemeJob {
    requested: Option<PointerLook>,
    installed: Option<String>,
}

static X_CURSOR_THEME_JOB: Mutex<XCursorThemeJob> = Mutex::new(XCursorThemeJob {
    requested: None,
    installed: None,
});

/// Held while a theme is written, so two drawings never install at once and
/// one for a pointer the person has since left never retires the newer one.
static X_CURSOR_THEME_INSTALL: Mutex<()> = Mutex::new(());

/// Only expose a theme once written on disk; toolkits given a missing name fall back to core font
/// and won't retry when it appears.
pub(super) fn installed_x_cursor_theme() -> Option<String> {
    X_CURSOR_THEME_JOB
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .installed
        .clone()
}

/// Must be called on active-generation events, not during restore, so rejected candidate
/// generations don't clobber the active theme.
pub(super) fn start_x_cursor_theme() {
    let Some(home) = session_home() else {
        return;
    };
    let look = PointerLook::current();
    {
        let mut job = X_CURSOR_THEME_JOB
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if job.requested == Some(look) {
            return;
        }
        job.requested = Some(look);
    }
    let pack = current_cursor_pack();
    let icons = x_cursor_theme_directory(home);
    let spawned = std::thread::Builder::new()
        .name("x-cursor-theme".into())
        .spawn(move || {
            // Drawing every cursor at every size is a fraction of a second of
            // work nobody is waiting on; the thread answering the broker is
            // drawing what the person is looking at.
            // SAFETY: `setpriority` reads only its arguments; on Linux a
            // process ID of zero names the calling thread alone.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, X_CURSOR_THEME_NICE) };
            let theme = x_cursor_theme_for_pack(look, pack.as_deref());
            let _installing = X_CURSOR_THEME_INSTALL
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let still_wanted = |job: &XCursorThemeJob| job.requested == Some(look);
            if !still_wanted(
                &X_CURSOR_THEME_JOB
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ) {
                return;
            }
            match install_x_cursor_theme(&icons, &theme) {
                Ok(retired) => {
                    let (files, links) = (theme.files.len(), theme.links.len());
                    // Recorded before it is reported, so whoever reads the
                    // report knows the next composition names the theme.
                    let mut job = X_CURSOR_THEME_JOB
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if still_wanted(&job) {
                        job.installed = Some(theme.name);
                    }
                    drop(job);
                    eprintln!(
                        "x_cursor_theme_installed files={files} links={links} retired={retired}"
                    );
                }
                Err(error) => eprintln!(
                    "x_cursor_theme_unavailable kind={:?} error={error}",
                    error.kind()
                ),
            }
        });
    if let Err(error) = spawned {
        // Asked for again on the next event, rather than never.
        X_CURSOR_THEME_JOB
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .requested = None;
        eprintln!("x_cursor_theme_unavailable kind=spawn error={error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole theme, drawn once for every test that reads it: drawing every
    /// cursor at every size is the one costly thing here.
    static THEME: LazyLock<XCursorTheme> = LazyLock::new(x_cursor_theme);

    fn word(file: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(file[at..at + 4].try_into().unwrap())
    }

    /// Reads an Xcursor file the way libXcursor and Chromium do: the header,
    /// then every image the table of contents points at.
    fn read_xcursor(file: &[u8]) -> Vec<XCursorImage> {
        assert_eq!(&file[..4], XCURSOR_MAGIC);
        assert_eq!(word(file, 4), XCURSOR_FILE_HEADER_BYTES);
        assert_eq!(word(file, 8), XCURSOR_FILE_VERSION);
        let count = word(file, 12) as usize;
        (0..count)
            .map(|index| {
                let entry = 16 + index * 12;
                assert_eq!(word(file, entry), XCURSOR_IMAGE_TYPE);
                let nominal = word(file, entry + 4);
                let at = word(file, entry + 8) as usize;
                assert_eq!(word(file, at), XCURSOR_IMAGE_HEADER_BYTES);
                assert_eq!(word(file, at + 4), XCURSOR_IMAGE_TYPE);
                assert_eq!(word(file, at + 8), nominal, "the chunk repeats its size");
                assert_eq!(word(file, at + 12), XCURSOR_IMAGE_VERSION);
                let (width, height) = (word(file, at + 16), word(file, at + 20));
                let hotspot = (word(file, at + 24), word(file, at + 28));
                assert_eq!(word(file, at + 32), 0, "a still image has no delay");
                let pixels = (0..(width * height) as usize)
                    .map(|pixel| word(file, at + 36 + 4 * pixel))
                    .collect();
                XCursorImage {
                    nominal,
                    width,
                    height,
                    hotspot,
                    pixels,
                }
            })
            .collect()
    }

    fn at_hotspot(image: &XCursorImage, x: i32, y: i32) -> u32 {
        let column = i64::from(image.hotspot.0) + i64::from(x);
        let row = i64::from(image.hotspot.1) + i64::from(y);
        if column < 0
            || row < 0
            || column >= i64::from(image.width)
            || row >= i64::from(image.height)
        {
            return 0;
        }
        image.pixels[(row * i64::from(image.width) + column) as usize]
    }

    /// Verifies each Xcursor image matches the compositor's own spans pixel-for-pixel and
    /// hotspot-for-hotspot (e.g. 48px for Steam's X server at scale 2).
    #[test]
    fn every_image_is_the_desktops_own_drawing_at_its_scale() {
        for &(cursor, _) in X_CURSOR_NAMES {
            for (nominal, scale_percent) in [(24, 100), (48, 200), (72, 300)] {
                let image = x_cursor_image(cursor, nominal);
                let mut drawn = BTreeMap::new();
                // The inverse of `device_pixel_scene_units`, which rounds.
                let device = |units: i32| {
                    (f64::from(units) * f64::from(scale_percent)
                        / (100.0 * f64::from(SCENE_UNITS_PER_PIXEL)))
                    .round() as i32
                };
                for span in cursor_art(cursor, scale_percent, 0).iter() {
                    let (left, top) = (device(span.dx), device(span.dy));
                    let right = device(span.dx + span.width);
                    let bottom = device(span.dy + span.height);
                    let [red, green, blue, alpha] = span.rgba;
                    for y in top..bottom {
                        for x in left..right {
                            drawn.insert((x, y), u32::from_be_bytes([alpha, red, green, blue]));
                        }
                    }
                }
                assert!(!drawn.is_empty(), "{cursor:?} draws something");
                let left = -(image.hotspot.0 as i32);
                let top = -(image.hotspot.1 as i32);
                for y in top..top + image.height as i32 {
                    for x in left..left + image.width as i32 {
                        assert_eq!(
                            at_hotspot(&image, x, y),
                            drawn.get(&(x, y)).copied().unwrap_or(0),
                            "{cursor:?} at {nominal} differs from the desktop at ({x}, {y})"
                        );
                    }
                }
                for &(x, y) in drawn.keys() {
                    assert!(
                        x >= left
                            && y >= top
                            && x < left + image.width as i32
                            && y < top + image.height as i32,
                        "{cursor:?} at {nominal} leaves out the desktop's pixel ({x}, {y})"
                    );
                }
            }
        }
    }

    /// Each image is as large as its nominal size says: the arrow stands about
    /// as tall as the size a toolkit asked for, which is the convention every
    /// cursor theme keeps, with its tip on the hotspot.
    #[test]
    fn the_arrow_stands_as_tall_as_the_size_it_was_asked_for() {
        for nominal in X_CURSOR_THEME_SIZES {
            let image = x_cursor_image(PointerCursor::Default, nominal);
            let inked_rows = (0..image.height)
                .filter(|&row| {
                    (0..image.width).any(|column| {
                        image.pixels[(row * image.width + column) as usize] >> 24 != 0
                    })
                })
                .count() as f32;
            let nominal = nominal as f32;
            assert!(
                (nominal * 0.95..=nominal * 1.15).contains(&inked_rows),
                "the arrow is {inked_rows} pixels tall at nominal size {nominal}"
            );
            assert_eq!(at_hotspot(&image, 0, 0) >> 24, 255, "the tip is inked");
            let outline = (CURSOR_OUTLINE * nominal / X_CURSOR_SIZE as f32).ceil() as i32;
            assert_eq!(
                at_hotspot(&image, -outline - 1, -outline - 1),
                0,
                "nothing is drawn beyond the tip's outline"
            );
        }
    }

    /// The file is what libXcursor and Chromium read: one still image per
    /// nominal size, in size order, each with its hotspot inside it.
    #[test]
    fn a_cursor_file_holds_one_still_image_per_size() {
        let theme = &*THEME;
        for (name, bytes) in &theme.files {
            let images = read_xcursor(bytes);
            assert_eq!(
                images.iter().map(|image| image.nominal).collect::<Vec<_>>(),
                X_CURSOR_THEME_SIZES,
                "{name}"
            );
            for image in &images {
                assert!(image.hotspot.0 < image.width && image.hotspot.1 < image.height);
                assert!(
                    image.width <= 4 * image.nominal && image.height <= 4 * image.nominal,
                    "{name} at {} is {}x{}",
                    image.nominal,
                    image.width,
                    image.height
                );
            }
        }
        let (cursor, names) = X_CURSOR_NAMES[0];
        assert_eq!(
            read_xcursor(&theme.files[names[0]]),
            X_CURSOR_THEME_SIZES
                .iter()
                .map(|&nominal| x_cursor_image(cursor, nominal))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn every_name_resolves_to_its_own_drawing() {
        let theme = &*THEME;
        let mut seen = BTreeSet::new();
        for &(cursor, names) in X_CURSOR_NAMES {
            let expected = xcursor_file(
                &X_CURSOR_THEME_SIZES
                    .iter()
                    .map(|&nominal| x_cursor_image(cursor, nominal))
                    .collect::<Vec<_>>(),
            );
            for &name in names {
                assert!(seen.insert(name), "{name} is named twice");
                let stored = theme.links.get(name).copied().unwrap_or(name);
                assert!(!theme.links.contains_key(stored), "{name} links to a link");
                assert_eq!(theme.files[stored], expected, "{name} draws {cursor:?}");
            }
        }
        assert_eq!(
            theme.files.len() + theme.links.len(),
            seen.len(),
            "the theme holds exactly the names it answers"
        );
        assert_eq!(theme.links["w-resize"], "e-resize");
        assert_eq!(theme.links["ew-resize"], "e-resize");
        assert_eq!(theme.links["left_ptr"], "default");
        assert_eq!(theme.links["hand2"], "pointer");
        assert_eq!(theme.links["xterm"], "text");
        // Chromium's arrow, hand and text beam, by the names it asks for.
        for name in [
            "left_ptr",
            "hand2",
            "pointer",
            "xterm",
            "text",
            "left_ptr_watch",
            "watch",
        ] {
            assert!(
                theme.files.contains_key(name) || theme.links.contains_key(name),
                "{name}"
            );
        }
    }

    /// The names SeedDesk's X server turns into cursor shapes are the names
    /// the theme answers, with the same drawing, so a program sees the same
    /// pointer whether it names its cursor or loads it from the theme.
    #[test]
    fn the_theme_answers_every_name_the_x_server_translates_alike() {
        let patch = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/xwayland-cursor-shapes.patch"
        ));
        let theme_names: BTreeMap<&str, PointerCursor> = X_CURSOR_NAMES
            .iter()
            .flat_map(|&(cursor, names)| names.iter().map(move |&name| (name, cursor)))
            .collect();
        let mut translated = 0;
        for line in patch.lines() {
            let Some(entry) = line
                .trim_start_matches('+')
                .trim()
                .strip_prefix("NAMED_CURSOR(\"")
            else {
                continue;
            };
            let (name, shape) = entry
                .strip_suffix("),")
                .and_then(|entry| entry.split_once("\", "))
                .unwrap_or_else(|| panic!("unreadable translation {line:?}"));
            let shape: PointerCursor =
                serde_json::from_value(serde_json::Value::String(shape.to_ascii_lowercase()))
                    .unwrap_or_else(|_| panic!("{shape} is a cursor shape"));
            assert_eq!(
                theme_names.get(name),
                Some(&shape),
                "the X server shows {name} as {shape:?}"
            );
            translated += 1;
        }
        assert!(translated > 100, "the patch's table was read");
    }

    /// Content-hashed names force a running Chromium to reload cursors when any pixel changes;
    /// adopts a temporary pointer theme via a drop guard.
    fn adopting_pointer(
        edit: impl FnOnce(&mut seeddesk_ui::appearance::theme::Theme),
    ) -> impl Drop {
        struct Restore(seeddesk_ui::appearance::Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                seeddesk_ui::appearance::adopt(self.0.clone());
            }
        }
        let restore = Restore(seeddesk_ui::appearance::current());
        let mut theme = seeddesk_ui::appearance::theme::Theme::original();
        edit(&mut theme);
        let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
        snapshot.theme = Some(std::sync::Arc::new(
            seeddesk_ui::appearance::theme::Published {
                accent: snapshot.preferences.accent,
                theme,
            },
        ));
        seeddesk_ui::appearance::adopt(snapshot);
        restore
    }

    #[test]
    fn a_theme_drawing_the_pointer_differently_names_a_different_cursor_theme() {
        let original = PointerLook::current();
        let name = |look: PointerLook| x_cursor_theme_for(look).name;
        let drawn = name(original);
        assert_eq!(
            drawn, THEME.name,
            "Original's pointer is the theme drawn so far"
        );
        assert_eq!(
            drawn,
            name(original),
            "the same pointer names the same theme"
        );
        let heavier = PointerLook::new(original.colours, 2.0, PointerShapes::Standard);
        let angular =
            PointerLook::with_pack(original.colours, original.outline(), &angular_cursor_pack());
        let cathedral = PointerLook::with_pack(
            original.colours,
            original.outline(),
            &cathedral_cursor_pack(),
        );
        let blue = PointerLook::new(
            [[20, 40, 90, 255], original.colours[1]],
            original.outline(),
            PointerShapes::Standard,
        );
        let names = [
            drawn,
            name(heavier),
            name(angular),
            name(cathedral),
            name(blue),
        ];
        for (index, one) in names.iter().enumerate() {
            assert!(generated_theme_name(one), "{one}");
            for other in &names[index + 1..] {
                assert_ne!(one, other, "two pointers drawn differently share a theme");
            }
        }
        let _theme = adopting_pointer(|theme| {
            theme.icons.pointer.outline = 2.0;
            theme.icons.pointer.pack = Some(angular_cursor_pack());
            theme.palette.shell.pointer_fill =
                seeddesk_ui::appearance::theme::Color::rgb(20, 40, 90);
        });
        let themed = PointerLook::current();
        assert_eq!(themed.outline(), 2.0);
        assert_eq!(
            themed.shapes,
            PointerShapes::Pack(angular_cursor_pack().content_hash())
        );
        assert_eq!(themed.colours[0], [20, 40, 90, 255]);
        assert_ne!(name(themed), names[0]);
        assert_eq!(
            x_cursor_theme().name,
            name(themed),
            "the theme drawn now is the themed one"
        );
    }

    #[test]
    fn a_changed_drawing_is_a_differently_named_theme() {
        let theme = &*THEME;
        assert_eq!(theme.name, x_cursor_theme().name, "drawing it again agrees");
        assert!(generated_theme_name(&theme.name), "{}", theme.name);
        let mut redrawn = theme.clone();
        let file = redrawn.files.get_mut("pointer").unwrap();
        let last = file.len() - 1;
        file[last] ^= 1;
        assert_ne!(
            x_cursor_theme_name(&redrawn.files, &redrawn.links),
            theme.name
        );
        let mut relinked = theme.clone();
        relinked.links.insert("hand2", "default");
        assert_ne!(
            x_cursor_theme_name(&relinked.files, &relinked.links),
            theme.name
        );
    }

    fn installed_names(icons: &Path) -> BTreeSet<String> {
        fs::read_dir(icons)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    fn small_theme(pixel: u8) -> XCursorTheme {
        let image = XCursorImage {
            nominal: 24,
            width: 2,
            height: 1,
            hotspot: (0, 0),
            pixels: vec![u32::from_be_bytes([255, pixel, 0, 0]), 0],
        };
        let files = BTreeMap::from([("default", xcursor_file(&[image]))]);
        let links = BTreeMap::from([("left_ptr", "default")]);
        let name = x_cursor_theme_name(&files, &links);
        XCursorTheme { name, files, links }
    }

    /// Verifies idempotent installs, replacement of prior SeedDesk themes without touching foreign
    /// ones, and relative symlinks so containers mounting home elsewhere still follow them.
    #[test]
    fn a_redrawn_pointer_replaces_the_theme_this_desktop_wrote_before() {
        let home = tempfile::tempdir().unwrap();
        let icons = x_cursor_theme_directory(home.path());
        assert!(icons.ends_with(".local/share/icons"));
        fs::create_dir_all(icons.join("Adwaita/cursors")).unwrap();
        // Named like ours but written by somebody else: no marker.
        let foreign = format!("{X_CURSOR_THEME_PREFIX}0123456789abcdef");
        fs::create_dir_all(icons.join(&foreign)).unwrap();
        seeddesk_atomic_file::write(icons.join(&foreign).join("index.theme"), "[Icon Theme]\n")
            .unwrap();

        let first = small_theme(1);
        assert_eq!(install_x_cursor_theme(&icons, &first).unwrap(), 0);
        let directory = icons.join(&first.name);
        assert_eq!(
            fs::read_to_string(directory.join("index.theme")).unwrap(),
            X_CURSOR_THEME_INDEX
        );
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o755,
            "the theme is readable like any other"
        );
        assert_eq!(
            fs::read(directory.join("cursors/default")).unwrap(),
            first.files["default"]
        );
        assert_eq!(
            fs::read_link(directory.join("cursors/left_ptr")).unwrap(),
            Path::new("default")
        );
        assert_eq!(
            fs::read(directory.join("cursors/left_ptr")).unwrap(),
            first.files["default"]
        );
        let written = fs::metadata(directory.join("cursors/default"))
            .unwrap()
            .ino();
        assert_eq!(install_x_cursor_theme(&icons, &first).unwrap(), 0);
        assert_eq!(
            fs::metadata(directory.join("cursors/default"))
                .unwrap()
                .ino(),
            written,
            "a theme in place is not written again"
        );

        let second = small_theme(2);
        assert_ne!(second.name, first.name);
        assert_eq!(install_x_cursor_theme(&icons, &second).unwrap(), 1);
        assert_eq!(
            installed_names(&icons),
            BTreeSet::from(["Adwaita".to_owned(), foreign.clone(), second.name.clone()])
        );
    }

    /// A theme of the right name that lost a file, and the scratch directory
    /// of an installation that never finished, are both repaired by the next
    /// installation rather than trusted.
    #[test]
    fn an_incomplete_theme_is_written_again() {
        let home = tempfile::tempdir().unwrap();
        let icons = x_cursor_theme_directory(home.path());
        let theme = small_theme(3);
        install_x_cursor_theme(&icons, &theme).unwrap();
        fs::remove_file(icons.join(&theme.name).join("cursors/left_ptr")).unwrap();
        fs::create_dir_all(
            icons
                .join(format!("{X_CURSOR_THEME_SCRATCH_PREFIX}interrupted"))
                .join("cursors"),
        )
        .unwrap();
        install_x_cursor_theme(&icons, &theme).unwrap();
        assert_eq!(
            fs::read_link(icons.join(&theme.name).join("cursors/left_ptr")).unwrap(),
            Path::new("default")
        );
        assert_eq!(
            installed_names(&icons),
            BTreeSet::from([theme.name.clone()])
        );
    }

    #[test]
    fn custom_cursor_packs_hash_distinctly_and_generate_xcursor_themes_off_main_thread() {
        let pack_a: CursorPack = serde_json::from_str(
            r#"{
                "line_style": "square",
                "roles": {
                    "arrow": {
                        "shapes": [
                            { "kind": "path", "d": "M 0 0 L 15 11 L 7 12 L 0 19 Z" }
                        ]
                    }
                }
            }"#,
        )
        .expect("pack A parses");
        let pack_b: CursorPack = serde_json::from_str(
            r#"{
                "line_style": "square",
                "roles": {
                    "arrow": {
                        "shapes": [
                            { "kind": "path", "d": "M 0 0 L 15 11 L 7 12 L 0 19 Z" },
                            { "kind": "circle", "center": [4.5, 9.0], "radius": 1.6, "cut": true }
                        ]
                    }
                }
            }"#,
        )
        .expect("pack B parses");
        pack_a.validate().expect("pack A validates");
        pack_b.validate().expect("pack B validates");
        assert_ne!(pack_a.content_hash(), pack_b.content_hash());

        let standard = PointerLook::current();
        let (look_a, captured_a) = {
            let _guard = adopting_pointer(|theme| {
                theme.icons.pointer.pack = Some(pack_a.clone());
            });
            (PointerLook::current(), current_cursor_pack())
        };
        let (look_b, captured_b) = {
            let _guard = adopting_pointer(|theme| {
                theme.icons.pointer.pack = Some(pack_b.clone());
            });
            (PointerLook::current(), current_cursor_pack())
        };
        assert_eq!(look_a.pack_hash(), Some(pack_a.content_hash()));
        assert_eq!(look_b.pack_hash(), Some(pack_b.content_hash()));
        assert_ne!(look_a, look_b);
        assert_ne!(look_a, standard);

        // Simulate the background "x-cursor-theme" thread where thread-local appearance is still
        // Original: explicit pack snapshots must still produce distinct custom Xcursor themes.
        let theme_a =
            std::thread::spawn(move || x_cursor_theme_for_pack(look_a, captured_a.as_deref()))
                .join()
                .expect("worker thread A");
        let theme_b =
            std::thread::spawn(move || x_cursor_theme_for_pack(look_b, captured_b.as_deref()))
                .join()
                .expect("worker thread B");
        assert!(generated_theme_name(&theme_a.name), "{}", theme_a.name);
        assert!(generated_theme_name(&theme_b.name), "{}", theme_b.name);
        assert_ne!(theme_a.name, THEME.name);
        assert_ne!(theme_b.name, THEME.name);
        assert_ne!(theme_a.name, theme_b.name);
        assert_ne!(theme_a.files["default"], THEME.files["default"]);
        assert_ne!(theme_a.files["default"], theme_b.files["default"]);
    }
}
