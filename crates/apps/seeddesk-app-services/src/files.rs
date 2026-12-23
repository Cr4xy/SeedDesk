//! File chooser filters, shared file-name contracts, the size and count
//! readouts every app writes, and the small file mechanisms an app uses
//! without a file browser: a free name, a new file that never replaces one,
//! and a move that never replaces one either.
use std::fs;
use std::path::{Path, PathBuf};
pub trait FilterEntry {
    fn is_directory(&self) -> bool;
    fn is_unresolved_link(&self) -> bool;
    fn name(&self) -> &str;
}

impl<T: FilterEntry + ?Sized> FilterEntry for &T {
    fn is_directory(&self) -> bool {
        T::is_directory(*self)
    }
    fn is_unresolved_link(&self) -> bool {
        T::is_unresolved_link(*self)
    }
    fn name(&self) -> &str {
        T::name(*self)
    }
}

/// File chooser visibility filter; directories are always offered regardless of filter so users can
/// reach matching files.
/// Extensions are stored and compared lower-cased without a leading dot to match case variants like
/// .JPG and .jpg on Linux filesystems.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub label: String,
    /// The extensions offered. Empty offers everything, which is what a file
    /// explorer wants and what an **Open** panel falls back to.
    extensions: Vec<String>,
    folders_only: bool,
    model: seeddesk_service_wire::file_chooser::Filter,
}

impl Filter {
    #[must_use]
    pub fn everything() -> Self {
        Self {
            label: crate::localization::text("All files").to_owned(),
            extensions: Vec::new(),
            folders_only: false,
            model: seeddesk_service_wire::file_chooser::Filter::everything(),
        }
    }

    #[must_use]
    pub fn offering(
        label: impl Into<String>,
        rules: Vec<seeddesk_service_wire::file_chooser::FilterRule>,
    ) -> Self {
        let label = label.into();
        Self {
            model: seeddesk_service_wire::file_chooser::Filter::from_rules(label.clone(), rules),
            label,
            extensions: Vec::new(),
            folders_only: false,
        }
    }

    #[must_use]
    pub fn only_folders() -> Self {
        Self {
            label: crate::localization::text("Folders").to_owned(),
            extensions: Vec::new(),
            folders_only: true,
            model: seeddesk_service_wire::file_chooser::Filter::everything(),
        }
    }

    /// A filter offering exactly these extensions, given with or without their
    /// dots and in any case.
    #[must_use]
    pub fn named<I, S>(label: impl Into<String>, extensions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let label = label.into();
        let extensions = extensions
            .into_iter()
            .map(|extension| extension.as_ref().trim_start_matches('.').to_lowercase())
            .filter(|extension| !extension.is_empty())
            .collect::<Vec<_>>();
        Self {
            model: seeddesk_service_wire::file_chooser::Filter::named_extensions(
                label.clone(),
                &extensions,
            ),
            label,
            extensions,
            folders_only: false,
        }
    }

    #[must_use]
    pub fn offers_everything(&self) -> bool {
        self.model.offers_everything()
    }

    /// The extensions this filter offers, lower-cased and without their dots.
    #[must_use]
    pub fn extensions(&self) -> &[String] {
        &self.extensions
    }

    #[must_use]
    pub fn rules(&self) -> &[seeddesk_service_wire::file_chooser::FilterRule] {
        self.model.rules()
    }

    /// The extension a name is offered under when it is saved with nothing
    /// typed after the dot, which is the first one this filter names.
    #[must_use]
    pub fn default_extension(&self) -> Option<&str> {
        self.model.default_extension()
    }

    #[must_use]
    pub fn offers(&self, entry: &impl FilterEntry) -> bool {
        // Unresolved links may point to directories, so keep them visible until resolved.
        if entry.is_directory() || entry.is_unresolved_link() {
            return true;
        }
        !self.folders_only && self.offers_name(entry.name())
    }

    #[must_use]
    pub const fn offers_folders_only(&self) -> bool {
        self.folders_only
    }

    /// Whether one name is offered, judged on its extension alone.
    #[must_use]
    pub fn offers_name(&self, name: &str) -> bool {
        self.model.offers_name(name.as_bytes())
    }

    /// Strips a trailing extension only if offered by this filter, so switching save filters
    /// replaces the old extension rather than stacking (e.g. holiday.png -> holiday.mp4).
    #[must_use]
    pub fn without_its_ending<'a>(&self, name: &'a str) -> &'a str {
        self.model.without_its_ending(name)
    }

    /// `name` with this filter's own extension put on it, when it has none of
    /// the ones offered. A **Save as** panel offers a name that already ends
    /// the right way rather than making somebody remember.
    #[must_use]
    pub fn ended_the_right_way(&self, name: &str) -> String {
        self.model.ended_the_right_way(name)
    }

    /// `name` once this filter was chosen in place of `previous`: with this
    /// filter's ending where the other's was, and as it is when this filter
    /// offers it already or has no ending to give it.
    #[must_use]
    pub fn renamed_from(&self, previous: &Self, name: &str) -> String {
        self.model.renamed_from(&previous.model, name)
    }
}

/// English catalogue key explaining why a typed file name is invalid, or none.
pub fn invalid_name_reason(name: &str) -> Option<&'static str> {
    let key = if name.is_empty() {
        "A name cannot be empty."
    } else if name == "." || name == ".." {
        "That name means a directory that already exists."
    } else if name.contains('/') {
        "A name cannot contain a slash."
    } else if name.contains('\0') {
        "A name cannot contain a null character."
    } else if name.len() > 255 {
        "That name is longer than a file name may be."
    } else {
        return None;
    };
    Some(key)
}

pub fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The words the file mechanisms below say, from the common application
/// catalog. Opaque names and paths stay arguments or detail.
mod ui {
    use crate::localization::{self, OwnedMessage};
    pub use crate::presented::Presented;

    pub fn owned(key: &'static str, arguments: &[(&str, &str)]) -> OwnedMessage {
        localization::owned(key, arguments, None)
    }

    /// An owned heading with arbitrary display data beside it, outside
    /// template limits.
    pub fn detail(key: &str, detail: impl std::fmt::Display) -> String {
        format!("{}\n{}", localization::text(key), detail)
    }

    /// The message itself while its values fit a template; otherwise the
    /// fallback heading with the opaque values as detail.
    pub fn format_or_detail(
        key: &str,
        arguments: &[(&str, &str)],
        fallback: &str,
        detail: String,
    ) -> String {
        let fits = arguments.iter().all(|(_, value)| value.len() <= 4096)
            && arguments
                .iter()
                .map(|(_, value)| value.len())
                .sum::<usize>()
                <= 12288;
        if fits {
            localization::format(key, arguments)
        } else {
            format!("{}\n{}", localization::text(fallback), detail)
        }
    }
}

/// One size, written the way a disk is sold.
pub fn format_size(bytes: u64) -> String {
    crate::regional::size(bytes)
}

/// A fixed decimal form for diagnostic files and machine-readable text.
pub fn format_size_fixed(bytes: u64) -> String {
    crate::regional::size_fixed(bytes, false)
}

/// Formats powers-of-two byte counts (memory, caches, kernel KiB/pages) using IEC binary units
/// rather than decimal SI units ([`format_size`]).
pub fn format_binary_size(bytes: u64) -> String {
    crate::regional::binary_size(bytes)
}

/// Binary units in a fixed form, independent of the person's preferences.
pub fn format_binary_size_fixed(bytes: u64) -> String {
    crate::regional::size_fixed(bytes, true)
}

/// Formats a 0.0..=1.0 fraction as a clamped whole percentage, treating NaN as 0%.
pub fn format_percent(fraction: f64) -> String {
    let percent = if fraction.is_nan() {
        0.0
    } else {
        (fraction * 100.0).clamp(0.0, 100.0).round()
    };
    format!("{}%", crate::regional::decimal(percent, 0))
}

/// Formats a count with thousands separators.
/// Never use for numeric identifiers (such as PIDs), which are names rather than quantities.
pub fn format_thousands(count: impl Into<u128>) -> String {
    crate::regional::number_text(&count.into().to_string(), true)
}

pub fn format_count(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", crate::regional::integer(count))
    }
}

/// Relatime and lazytime still record access; only an explicit noatime mount disables it.
pub fn records_access_time(path: &Path) -> Result<bool, String> {
    rustix::fs::statvfs(path)
        .map(|statistics| {
            !statistics
                .f_flag
                .contains(rustix::fs::StatVfsMountFlags::NOATIME)
        })
        .map_err(|error| error.to_string())
}

pub fn contains(outer: &Path, inner: &Path) -> bool {
    inner == outer || inner.starts_with(outer)
}

/// An atomic move with no replacement, including dangling symlinks.
pub fn relocate(from: &Path, to: &Path) -> Result<(), String> {
    seeddesk_filesystem::rename_exclusive(from, to).map_err(|error| {
        if error == rustix::io::Errno::XDEV {
            "These locations are on different filesystems. Copy the item first, then decide separately how to remove the original.".to_owned()
        } else if matches!(error, rustix::io::Errno::INVAL | rustix::io::Errno::OPNOTSUPP) {
            format!("This filesystem cannot safely move or rename without replacing another name. Nothing was changed. Copy the item instead, then decide separately how to remove the original. Could not move {} to {}: {error}.", from.display(), to.display())
        } else {
            format!("Could not move {} to {}: {error}. Nothing at the destination was replaced.", from.display(), to.display())
        }
    })
}

/// Atomically renames source into directory `into` (preserving attributes); does not fall back to
/// copy-and-delete across filesystems and never deletes source on failure.
/// Errors if the move fails or `into` is inside `source`.
pub fn move_entry(source: &Path, into: &Path) -> Result<PathBuf, String> {
    move_entry_presented(source, into).map_err(|error| error.text)
}

pub fn move_entry_presented(source: &Path, into: &Path) -> Result<PathBuf, ui::Presented> {
    let name = source
        .file_name()
        .ok_or_else(|| ui::Presented::from(ui::owned("That cannot be moved.", &[])))?;
    if contains(source, into) {
        return Err(ui::Presented::from(ui::owned(
            "A directory cannot be moved into itself.",
            &[],
        )));
    }
    if source.parent() == Some(into) {
        return Ok(source.to_path_buf());
    }
    let destination = free_destination(into, name)
        .map_err(|error| {
            ui::Presented::from(format!(
                "Could not move {} to {}: {error}. Nothing was changed.",
                source.display(),
                into.display()
            ))
        })?
        .ok_or_else(|| {
            ui::Presented::from(ui::owned(
                "There are already too many things called that here.",
                &[],
            ))
        })?;
    relocate(source, &destination).map_err(ui::Presented::from)?;
    Ok(destination)
}

/// Preserve raw filenames when copying or moving; collisions get a suffix.
pub fn unique_raw_destination(directory: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
    free_destination(directory, name).ok().flatten()
}

/// The first of `name` and its copy names that nothing in `directory` has,
/// or `None` when all are taken. Only a name the filesystem says is not there
/// counts as free: one that cannot be looked up, in a closed folder or on a
/// drive with shorter names, is an error.
pub fn free_destination(
    directory: &Path,
    name: &std::ffi::OsStr,
) -> std::io::Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    first_free(
        directory,
        (0..COPY_NAMES).map(|attempt| copy_name(name.as_bytes(), attempt)),
    )
}

/// [`free_destination`] for something that is no copy: `report (2).txt`, `report (3).txt` and on.
/// A folder has no suffix, so its number always stands last.
pub fn numbered_destination(
    directory: &Path,
    name: &std::ffi::OsStr,
    folder: bool,
) -> std::io::Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    let name = name.as_bytes();
    let suffix = if folder {
        name.len()
    } else {
        extension_start(name)
    };
    first_free(
        directory,
        (1..COPY_NAMES).map(|number| match number {
            1 => name.to_vec(),
            number => marked_name(name, suffix, &format!(" ({number})")),
        }),
    )
}

fn first_free(
    directory: &Path,
    names: impl Iterator<Item = Vec<u8>>,
) -> std::io::Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    for name in names {
        let path = directory.join(std::ffi::OsString::from_vec(name));
        match path.symlink_metadata() {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Some(path)),
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// Returns `name` in `directory` or the first unused numbered suffix (checked via
/// `symlink_metadata` so dangling symlinks count as occupied).
/// Returns `None` rather than overwriting if all candidate suffixes are taken, or if a name cannot
/// be looked up.
pub fn unique_destination(directory: &Path, name: &str) -> Option<PathBuf> {
    unique_raw_destination(directory, name.as_ref())
}

/// Creates `directory` if missing and writes `bytes` to `name` or the first unused suffix via
/// exclusive creation, so concurrent writers never overwrite each other.
/// Errors if directory creation or writing fails, or all candidate names are taken.
pub fn write_new(directory: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    fs::create_dir_all(directory).map_err(|error| {
        ui::detail(
            "directory.create.failed.detail",
            format!("{}\n{}", directory.display(), error),
        )
    })?;
    write_new_prepared(directory, name, bytes, false)
}

/// Non-overwriting write in an app-owned private directory: creates missing directories owner-only,
/// seals existing destination directories, and creates new files with mode 0600.
/// Errors if privacy cannot be established, writing fails, or all candidate names are taken.
pub fn write_new_private(directory: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    crate::saved::make_directory(
        directory,
        crate::saved::Format::unversioned(u64::MAX).owner_only(),
    )
    .map_err(|error| error.to_string())?;
    write_new_prepared(directory, name, bytes, true)
}

fn write_new_prepared(
    directory: &Path,
    name: &str,
    bytes: &[u8],
    private: bool,
) -> Result<PathBuf, String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    for candidate in free_names(directory, name) {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        if private {
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(mut file) => {
                return file
                    .write_all(bytes)
                    .map(|()| candidate.clone())
                    .map_err(|error| {
                        ui::detail(
                            "file.write.failed.detail",
                            format!("{}\n{}", candidate.display(), error),
                        )
                    });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(ui::detail(
                    "file.write.failed.detail",
                    format!("{}\n{}", candidate.display(), error),
                ))
            }
        }
    }
    Err(ui::format_or_detail(
        "{name} could not be given a free name",
        &[("name", name)],
        "File operation failed",
        name.to_string(),
    ))
}

fn free_names<'a>(directory: &'a Path, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    free_name_candidates(name).map(move |candidate| directory.join(candidate))
}

pub fn free_name_candidates(name: &str) -> impl Iterator<Item = String> + '_ {
    (0..COPY_NAMES).map(move |attempt| {
        String::from_utf8(copy_name(name.as_bytes(), attempt))
            .expect("a name is shortened between its characters")
    })
}

/// How many names are tried before there are too many copies: the name
/// itself and its numbered ones.
const COPY_NAMES: usize = 1000;

/// The longest name Linux filesystems take, in bytes.
const NAME_MAX: usize = 255;

/// The name of copy `attempt` of `name`, where 0 is `name` itself. The number
/// stands before the suffix that says what the file is, and takes its room
/// from the part before it, so a long name still gives one that fits.
fn copy_name(name: &[u8], attempt: usize) -> Vec<u8> {
    let number = match attempt {
        0 => return name.to_vec(),
        1 => " (copy)".to_owned(),
        _ => format!(" (copy {attempt})"),
    };
    marked_name(name, extension_start(name), &number)
}

/// `name` with `number` in front of its suffix, which begins at `suffix`.
fn marked_name(name: &[u8], suffix: usize, number: &str) -> Vec<u8> {
    let (mut stem, mut extension) = name.split_at(suffix);
    if number.len() + extension.len() >= NAME_MAX {
        (stem, extension) = (name, b"");
    }
    let stem = shortened(stem, NAME_MAX - number.len() - extension.len());
    [stem, number.as_bytes(), extension].concat()
}

/// At most `room` bytes of `name`, never splitting a character of a name
/// that is valid UTF-8.
pub fn shortened(name: &[u8], room: usize) -> &[u8] {
    if name.len() <= room {
        return name;
    }
    match std::str::from_utf8(name) {
        Ok(text) => {
            let mut end = room;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            &name[..end]
        }
        Err(_) => &name[..room],
    }
}

/// Where the suffix that says what a file is begins. A packed archive has one
/// suffix of two parts, as renaming in File Explorer treats it. A dot file
/// has none: `.bashrc` is a name.
fn extension_start(name: &[u8]) -> usize {
    for suffix in [b".tar.bz2".as_slice(), b".tar.gz", b".tar.xz"] {
        let start = name.len().saturating_sub(suffix.len());
        if start > 0 && name[start..].eq_ignore_ascii_case(suffix) {
            return start;
        }
    }
    let hidden = usize::from(name.starts_with(b"."));
    match name[hidden..].iter().rposition(|byte| *byte == b'.') {
        Some(index) if index > 0 => hidden + index,
        _ => name.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Directory;
    use std::os::unix::fs::PermissionsExt;

    #[track_caller]
    fn make_dir(root: &Directory, name: &str) -> PathBuf {
        let path = root.join(name);
        fs::create_dir_all(&path).expect("a scratch directory");
        path
    }

    #[test]
    fn a_size_is_written_the_way_a_disk_is_sold() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1000), "1.0 kB");
        assert_eq!(format_size(1500), "1.5 kB");
        assert_eq!(format_size(15_000), "15 kB");
        assert_eq!(format_size(4_000_787_030_016), "4.0 TB");
        assert_eq!(
            format_size(u64::MAX),
            "18447 PB",
            "a size past the last unit keeps counting in that unit"
        );
    }

    #[test]
    fn memory_is_written_in_the_units_it_is_really_counted_in() {
        assert_eq!(format_binary_size(0), "0 B");
        assert_eq!(format_binary_size(1023), "1023 B");
        assert_eq!(format_binary_size(1024), "1 KiB");
        assert_eq!(format_binary_size(4096), "4 KiB");
        assert_eq!(format_binary_size(1024 * 1024), "1.0 MiB");
        assert_eq!(format_binary_size(45 * 1024 * 1024), "45 MiB");
        assert_eq!(
            format_binary_size(3 * 1024 * 1024 * 1024 + 512 * 1024 * 1024),
            "3.5 GiB"
        );
        assert_eq!(
            format_binary_size(u64::MAX),
            "16384 PiB",
            "an amount past the last unit keeps counting in that unit"
        );
    }

    #[test]
    fn a_share_is_a_percentage_that_cannot_leave_its_range() {
        assert_eq!(format_percent(0.0), "0%");
        assert_eq!(format_percent(0.074), "7%");
        assert_eq!(format_percent(1.0), "100%");
        assert_eq!(format_percent(1.4), "100%", "no meter reads past full");
        assert_eq!(format_percent(-0.2), "0%");
        assert_eq!(format_percent(f64::NAN), "0%");
        assert_eq!(format_percent(f64::INFINITY), "100%");
    }

    #[test]
    fn counts_are_grouped_and_short_ones_are_left_alone() {
        assert_eq!(format_thousands(0_u64), "0");
        assert_eq!(format_thousands(7_u64), "7");
        assert_eq!(format_thousands(999_u64), "999");
        assert_eq!(format_thousands(1000_u64), "1,000");
        assert_eq!(format_thousands(1204_u64), "1,204");
        assert_eq!(format_thousands(1_234_567_u32), "1,234,567");
        assert_eq!(
            format_thousands(u128::from(u64::MAX) * 10),
            "184,467,440,737,095,516,150",
            "a count wider than a machine word is grouped all the way"
        );
    }

    #[test]
    fn a_count_carries_the_plural_it_needs() {
        assert_eq!(format_count(0, "item", "items"), "0 items");
        assert_eq!(format_count(1, "item", "items"), "1 item");
        assert_eq!(format_count(7, "item", "items"), "7 items");
    }

    #[test]
    fn one_path_is_inside_another_only_when_it_really_is() {
        assert!(contains(Path::new("/home"), Path::new("/home/seeddesk")));
        assert!(contains(Path::new("/home"), Path::new("/home")));
        assert!(!contains(Path::new("/home"), Path::new("/homework")));
        assert!(!contains(Path::new("/home/seeddesk"), Path::new("/home")));
    }

    #[test]
    fn access_time_evidence_comes_from_the_paths_filesystem() {
        let root = Directory::new("files-access-time");
        let statistics = rustix::fs::statvfs(&root.path).unwrap();
        assert_eq!(
            super::records_access_time(&root.path).unwrap(),
            !statistics
                .f_flag
                .contains(rustix::fs::StatVfsMountFlags::NOATIME)
        );
        assert!(super::records_access_time(&root.path.join("absent")).is_err());
    }

    #[test]
    fn moving_takes_the_entry_with_it() {
        let scratch = Directory::new("files-move");
        scratch.write("wandering.txt", "here");
        let file = scratch.join("wandering.txt");
        let into = make_dir(&scratch, "elsewhere");
        let landed = move_entry(&file, &into).expect("the move");
        assert_eq!(landed, into.join("wandering.txt"));
        assert!(!file.exists());
        assert_eq!(fs::read_to_string(&landed).expect("read"), "here");
        assert_eq!(
            move_entry(&landed, &into).expect("moving where it already is"),
            landed,
            "and moving something into the directory it is in changes nothing"
        );
    }

    #[test]
    fn a_taken_name_gets_the_nearest_free_one() {
        let scratch = Directory::new("files-unique");
        assert_eq!(
            unique_destination(&scratch.path, "free.txt"),
            Some(scratch.path.join("free.txt"))
        );
        scratch.write("taken.txt", "");
        assert_eq!(
            unique_destination(&scratch.path, "taken.txt"),
            Some(scratch.path.join("taken (copy).txt"))
        );
        let missing = scratch.path.join("not-created");
        assert_eq!(
            unique_destination(&missing, "x"),
            Some(missing.join("x")),
            "a name in a directory that is not there is still free"
        );
    }

    #[test]
    fn a_long_names_copy_fits_and_keeps_its_whole_suffix() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let scratch = Directory::new("files-unique-long");
        // 255 bytes, ending its stem in the middle of two-byte characters.
        for (stem, suffix) in [("ä".repeat(124), ".tar.gz"), ("a".repeat(251), ".txt")] {
            let name = format!("{stem}{suffix}");
            assert_eq!(name.len(), 255);
            scratch.write(&name, "");
            for number in [" (copy)", " (copy 2)"] {
                let free = unique_destination(&scratch.path, &name).expect("a free name");
                let free = free.file_name().unwrap().to_str().unwrap().to_owned();
                assert!((253..=255).contains(&free.len()), "{}", free.len());
                assert!(free.ends_with(&format!("{number}{suffix}")), "{free}");
                scratch.write(&free, "the filesystem takes it");
            }
        }
        // A name of raw bytes is numbered the same way.
        let raw = std::ffi::OsString::from_vec([vec![0xff; 251], b".txt".to_vec()].concat());
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(scratch.path.join(&raw))
            .expect("a raw name");
        let free = unique_raw_destination(&scratch.path, &raw).expect("a free name");
        let free = free.file_name().unwrap().as_bytes().to_vec();
        assert_eq!(free.len(), 255);
        assert!(free.ends_with(b" (copy).txt") && free.starts_with(&[0xff; 200]));

        // A "suffix" that leaves no room is no suffix.
        let dotted = format!("a.{}", "b".repeat(253));
        let copy = free_name_candidates(&dotted).nth(1).unwrap();
        assert_eq!(copy.len(), 255);
        assert!(copy.starts_with("a.bbb") && copy.ends_with("b (copy)"));
        for (name, copy) in [
            ("report.TAR.GZ", "report (copy).TAR.GZ"),
            (".tar.gz", ".tar (copy).gz"),
            (".bashrc", ".bashrc (copy)"),
            ("a.b.txt", "a.b (copy).txt"),
        ] {
            assert_eq!(free_name_candidates(name).nth(1).as_deref(), Some(copy));
        }
    }

    #[test]
    fn a_name_that_cannot_be_looked_up_is_never_free() {
        let scratch = Directory::new("files-unique-closed");
        // Longer than any name can be: nothing can be there, or be put there.
        let endless = "x".repeat(300);
        assert_eq!(unique_destination(&scratch.path, &endless), None);
        assert!(free_destination(&scratch.path, endless.as_ref()).is_err());
        let closed = make_dir(&scratch, "closed");
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o600)).unwrap();
        // An administrator may look anywhere.
        if closed.join("probe").symlink_metadata().unwrap_err().kind()
            == std::io::ErrorKind::PermissionDenied
        {
            assert_eq!(unique_destination(&closed, "free.txt"), None);
            scratch.write("free.txt", "");
            let refused = move_entry(&scratch.join("free.txt"), &closed).unwrap_err();
            assert!(refused.contains("Permission denied"), "{refused}");
        }
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn a_new_file_never_replaces_one_already_there() {
        let scratch = Directory::new("files-write-new");
        let into = scratch.path.join("Downloads");
        let first = write_new(&into, "report.pdf", b"one").expect("the first");
        let second = write_new(&into, "report.pdf", b"two").expect("the second");
        let third = write_new(&into, "report.pdf", b"three").expect("the third");
        let plain = write_new(&into, "README", b"four").expect("a name with no suffix");
        let again = write_new(&into, "README", b"five").expect("and again");
        assert_eq!(first, into.join("report.pdf"), "the directory is made");
        assert_eq!(second, into.join("report (copy).pdf"));
        assert_eq!(third, into.join("report (copy 2).pdf"));
        assert_eq!(plain, into.join("README"));
        assert_eq!(again, into.join("README (copy)"));
        assert_eq!(fs::read(&first).expect("read"), b"one");
        assert_eq!(fs::read(&third).expect("read"), b"three");
        assert_eq!(fs::read(&again).expect("read"), b"five");
    }

    #[test]
    fn private_new_files_seal_the_directory_before_writing() {
        let scratch = Directory::new("files-private-new");
        let into = make_dir(&scratch, "opened");
        fs::set_permissions(&into, fs::Permissions::from_mode(0o755)).unwrap();
        let legacy = into.join("legacy");
        seeddesk_atomic_file::write(&legacy, b"keep").unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o644)).unwrap();
        let first = write_new_private(&into, "report.pdf", b"one").unwrap();
        let second = write_new_private(&into, "report.pdf", b"two").unwrap();
        assert_eq!(
            fs::metadata(&into).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(second, into.join("report (copy).pdf"));
        assert_eq!(fs::read(first).unwrap(), b"one");
        assert_eq!(fs::read(second).unwrap(), b"two");
        assert_eq!(fs::read(&legacy).unwrap(), b"keep");
        assert_eq!(
            fs::metadata(&legacy).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let nested = scratch.path.join("new/sub");
        write_new_private(&nested, "x", b"x").unwrap();
        assert_eq!(
            fs::metadata(nested.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert!(write_new_private(&legacy, "x", b"x").is_err());
    }

    #[test]
    fn an_extension_is_the_suffix_that_says_what_a_file_is() {
        let split = |name: &'static str| name.split_at(extension_start(name.as_bytes()));
        assert_eq!(split("report.txt"), ("report", ".txt"));
        assert_eq!(split("report.tar.gz"), ("report", ".tar.gz"));
        assert_eq!(split("Makefile"), ("Makefile", ""));
        assert_eq!(split(".bashrc"), (".bashrc", ""));
        assert_eq!(split(".config.old"), (".config", ".old"));
    }
}
