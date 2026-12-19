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
            label: "All files".to_owned(),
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
            label: "Folders".to_owned(),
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
    let destination = unique_raw_destination(into, name).ok_or_else(|| {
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
    if let Some(name) = name.to_str() {
        return unique_destination(directory, name);
    }
    for attempt in 0..1000 {
        let mut name = name.to_os_string();
        if attempt > 0 {
            name.push(format!(" (copy {attempt})"));
        }
        let path = directory.join(name);
        if path.symlink_metadata().is_err() {
            return Some(path);
        }
    }
    None
}

/// Returns `name` in `directory` or the first unused numbered suffix (checked via
/// `symlink_metadata` so dangling symlinks count as occupied).
/// Returns `None` rather than overwriting if all candidate suffixes are taken.
pub fn unique_destination(directory: &Path, name: &str) -> Option<PathBuf> {
    free_names(directory, name).find(|candidate| candidate.symlink_metadata().is_err())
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
    let (stem, extension) = split_extension(name);
    std::iter::once(name.to_owned()).chain((1..1000).map(move |attempt| {
        let suffix = if attempt == 1 {
            " (copy)".to_owned()
        } else {
            format!(" (copy {attempt})")
        };
        format!("{stem}{suffix}{extension}")
    }))
}

/// A name split into the part a copy is numbered after and the suffix that
/// says what the file is. A dot file has no extension: `.bashrc` is a name.
fn split_extension(name: &str) -> (&str, &str) {
    let after_dot = name.strip_prefix('.').unwrap_or(name);
    match after_dot.rfind('.') {
        Some(index) if index > 0 => {
            let split = name.len() - after_dot.len() + index;
            (&name[..split], &name[split..])
        }
        _ => (name, ""),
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
        assert_eq!(split_extension("report.txt"), ("report", ".txt"));
        assert_eq!(split_extension("report.tar.gz"), ("report.tar", ".gz"));
        assert_eq!(split_extension("Makefile"), ("Makefile", ""));
        assert_eq!(split_extension(".bashrc"), (".bashrc", ""));
        assert_eq!(split_extension(".config.old"), (".config", ".old"));
    }
}
