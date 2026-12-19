//! External person approval CSV lists for young releases and unestablished crates.
//!
//! Each list's existence under `~/.local/share/seeddesk/dependency-approvals/v1/`
//! is the switch for its kind:
//! - absent: only the repository's list entry (`FRESHNESS_EXCEPTIONS`) or full
//!   `audits.toml` declaration counts;
//! - present: every matching release in the landing tree needs both its
//!   repository declaration and a matching receipt row here;
//! - present but unreadable or malformed: refuses, accepting nothing.
//!
//! Appending a receipt never creates a missing file. Writers serialize on a
//! sibling `HeldFlock` lock and replace the CSV whole through
//! [`seeddesk_atomic_file::Replacing`].

use super::*;

pub(super) const YOUNG_RELEASE_APPROVALS_FILE: &str = "young-release-approvals.csv";
pub(super) const UNESTABLISHED_CRATE_APPROVALS_FILE: &str = "unestablished-crate-approvals.csv";
pub(super) const YOUNG_RELEASE_HEADER: &str = "ecosystem,name,version,sha256,approved_at";
pub(super) const UNESTABLISHED_CRATE_HEADER: &str =
    "ecosystem,name,version,sha256,criteria,approved_at";
const MAX_APPROVAL_CSV_BYTES: u64 = 16 * 1024 * 1024;
const ADMITTING_CRITERIA: [&str; 2] = ["safe-to-run", "safe-to-deploy"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ApprovalFileState<T> {
    Absent,
    Active(Vec<T>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct YoungReleaseReceipt {
    pub(super) ecosystem: String,
    pub(super) name: String,
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) approved_at: String,
}

impl YoungReleaseReceipt {
    pub(super) fn matches(&self, ecosystem: &str, name: &str, version: &str, sha256: &str) -> bool {
        self.ecosystem == ecosystem
            && normalize_name(&self.ecosystem, &self.name) == normalize_name(ecosystem, name)
            && self.version == version
            && self.sha256 == sha256
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UnestablishedCrateReceipt {
    pub(super) ecosystem: String,
    pub(super) name: String,
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) criteria: String,
    pub(super) approved_at: String,
}

impl UnestablishedCrateReceipt {
    pub(super) fn matches(
        &self,
        ecosystem: &str,
        name: &str,
        version: &str,
        sha256: &str,
        allowed_criteria: &[String],
    ) -> bool {
        self.ecosystem == ecosystem
            && normalize_name(&self.ecosystem, &self.name) == normalize_name(ecosystem, name)
            && self.version == version
            && self.sha256 == sha256
            && allowed_criteria.iter().any(|item| item == &self.criteria)
    }

    pub(super) fn same_entry(
        &self,
        ecosystem: &str,
        name: &str,
        version: &str,
        sha256: &str,
        criteria: &str,
    ) -> bool {
        self.ecosystem == ecosystem
            && normalize_name(&self.ecosystem, &self.name) == normalize_name(ecosystem, name)
            && self.version == version
            && self.sha256 == sha256
            && self.criteria == criteria
    }
}

#[cfg(test)]
pub(super) fn young_release_approvals_path(home: &Path) -> PathBuf {
    seeddesk_core::sandbox::dependency_approvals_path_in(home).join(YOUNG_RELEASE_APPROVALS_FILE)
}

#[cfg(test)]
pub(super) fn unestablished_crate_approvals_path(home: &Path) -> PathBuf {
    seeddesk_core::sandbox::dependency_approvals_path_in(home)
        .join(UNESTABLISHED_CRATE_APPROVALS_FILE)
}

pub(super) fn normalize_name(ecosystem: &str, name: &str) -> String {
    if ecosystem == "crates.io" {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    }
}

pub(super) fn local_iso8601_now() -> String {
    let seconds =
        libc::time_t::try_from(seeddesk_core::clock::wall_since_epoch().as_secs()).unwrap_or(0);
    if let Some(tm) = seeddesk_core::clock::local_time(seconds) {
        let offset_seconds = tm.tm_gmtoff;
        let sign = if offset_seconds < 0 { '-' } else { '+' };
        let abs = offset_seconds.unsigned_abs();
        let hours = abs / 3600;
        let minutes = (abs % 3600) / 60;
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            hours,
            minutes,
        )
    } else {
        "1970-01-01T00:00:00+00:00".to_owned()
    }
}

pub(super) fn validate_ecosystem(value: &str) -> Result<()> {
    ensure!(
        matches!(value, "crates.io" | "native"),
        "ecosystem must be crates.io or native, got {value:?}"
    );
    Ok(())
}

pub(super) fn validate_package_name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 128
            && !value.contains("..")
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
        "invalid package name {value:?}"
    );
    Ok(())
}

pub(super) fn validate_version(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 128
            && value.as_bytes()[0].is_ascii_digit()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-')),
        "invalid release version {value:?}"
    );
    Ok(())
}

pub(super) fn validate_sha256(value: &str) -> Result<()> {
    ensure!(
        value.len() == 64
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid archive SHA-256 {value:?}"
    );
    Ok(())
}

pub(super) fn validate_criteria(value: &str) -> Result<()> {
    ensure!(
        ADMITTING_CRITERIA.contains(&value),
        "invalid audit criterion {value:?}"
    );
    Ok(())
}

fn validate_approved_at(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|b| (0x21..=0x7e).contains(&b) && b != b',' && b != b'"'),
        "invalid approved_at timestamp {value:?}"
    );
    Ok(())
}

/// Inspect the directory chain below `home` without creating anything, and
/// return the existing CSV's path and UTF-8 content or `None` when absent.
fn inspect_existing_csv(home: &Path, filename: &str) -> Result<Option<(PathBuf, String)>> {
    if !home.is_absolute() || home == Path::new("/") {
        bail!(
            "dependency approvals require an absolute home directory other than /, got {}",
            home.display()
        );
    }
    let effective_uid = unsafe { libc::geteuid() };
    let mut directory = home.to_path_buf();
    for component in Path::new(seeddesk_core::sandbox::DEPENDENCY_APPROVALS_RELATIVE).components() {
        directory.push(component);
        let metadata = match fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "inspect dependency approvals directory {}",
                        directory.display()
                    )
                });
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            bail!(
                "dependency approvals path {} must be a real directory",
                directory.display()
            );
        }
        if metadata.uid() != effective_uid {
            bail!(
                "dependency approvals directory {} must be owned by this account",
                directory.display()
            );
        }
    }
    let path = directory.join(filename);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect dependency approval list {}", path.display()));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!(
            "dependency approval list {} must be a regular file",
            path.display()
        );
    }
    if metadata.uid() != effective_uid {
        bail!(
            "dependency approval list {} must be owned by this account",
            path.display()
        );
    }
    if metadata.len() > MAX_APPROVAL_CSV_BYTES {
        bail!(
            "dependency approval list {} exceeds its {MAX_APPROVAL_CSV_BYTES}-byte limit",
            path.display()
        );
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open dependency approval list {}", path.display()))?;
    let opened = file
        .metadata()
        .with_context(|| format!("stat dependency approval list {}", path.display()))?;
    if !opened.is_file() || opened.uid() != effective_uid || opened.len() > MAX_APPROVAL_CSV_BYTES {
        bail!(
            "dependency approval list {} is not a bounded regular account-owned file",
            path.display()
        );
    }
    let mut raw = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_APPROVAL_CSV_BYTES + 1)
        .read_to_end(&mut raw)
        .with_context(|| format!("read dependency approval list {}", path.display()))?;
    if raw.len() as u64 > MAX_APPROVAL_CSV_BYTES {
        bail!(
            "dependency approval list {} exceeds its {MAX_APPROVAL_CSV_BYTES}-byte limit",
            path.display()
        );
    }
    let text = String::from_utf8(raw)
        .with_context(|| format!("dependency approval list {} is not UTF-8", path.display()))?;
    Ok(Some((path, text)))
}

fn parse_young_release_csv(text: &str, path: &Path) -> Result<Vec<YoungReleaseReceipt>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| anyhow!("dependency approval list {} is empty", path.display()))?;
    if header != YOUNG_RELEASE_HEADER {
        bail!(
            "dependency approval list {} has unexpected header {header:?}; expected {YOUNG_RELEASE_HEADER:?}",
            path.display()
        );
    }
    let mut receipts = Vec::new();
    for (index, line) in lines.enumerate() {
        let line_number = index + 2;
        let fields: Vec<&str> = line.split(',').collect();
        if fields.len() != 5 {
            bail!(
                "dependency approval list {} line {line_number} has {} columns; expected 5",
                path.display(),
                fields.len()
            );
        }
        validate_ecosystem(fields[0])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_package_name(fields[1])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_version(fields[2])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_sha256(fields[3])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_approved_at(fields[4])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        receipts.push(YoungReleaseReceipt {
            ecosystem: fields[0].to_owned(),
            name: fields[1].to_owned(),
            version: fields[2].to_owned(),
            sha256: fields[3].to_owned(),
            approved_at: fields[4].to_owned(),
        });
    }
    Ok(receipts)
}

fn parse_unestablished_crate_csv(
    text: &str,
    path: &Path,
) -> Result<Vec<UnestablishedCrateReceipt>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| anyhow!("dependency approval list {} is empty", path.display()))?;
    if header != UNESTABLISHED_CRATE_HEADER {
        bail!(
            "dependency approval list {} has unexpected header {header:?}; expected {UNESTABLISHED_CRATE_HEADER:?}",
            path.display()
        );
    }
    let mut receipts = Vec::new();
    for (index, line) in lines.enumerate() {
        let line_number = index + 2;
        let fields: Vec<&str> = line.split(',').collect();
        if fields.len() != 6 {
            bail!(
                "dependency approval list {} line {line_number} has {} columns; expected 6",
                path.display(),
                fields.len()
            );
        }
        validate_ecosystem(fields[0])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_package_name(fields[1])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_version(fields[2])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_sha256(fields[3])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_criteria(fields[4])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        validate_approved_at(fields[5])
            .with_context(|| format!("{} line {line_number}", path.display()))?;
        receipts.push(UnestablishedCrateReceipt {
            ecosystem: fields[0].to_owned(),
            name: fields[1].to_owned(),
            version: fields[2].to_owned(),
            sha256: fields[3].to_owned(),
            criteria: fields[4].to_owned(),
            approved_at: fields[5].to_owned(),
        });
    }
    Ok(receipts)
}

pub(super) fn read_young_release_approvals(
    home: &Path,
) -> Result<ApprovalFileState<YoungReleaseReceipt>> {
    match inspect_existing_csv(home, YOUNG_RELEASE_APPROVALS_FILE)? {
        None => Ok(ApprovalFileState::Absent),
        Some((path, text)) => Ok(ApprovalFileState::Active(parse_young_release_csv(
            &text, &path,
        )?)),
    }
}

pub(super) fn read_unestablished_crate_approvals(
    home: &Path,
) -> Result<ApprovalFileState<UnestablishedCrateReceipt>> {
    match inspect_existing_csv(home, UNESTABLISHED_CRATE_APPROVALS_FILE)? {
        None => Ok(ApprovalFileState::Absent),
        Some((path, text)) => Ok(ApprovalFileState::Active(parse_unestablished_crate_csv(
            &text, &path,
        )?)),
    }
}

fn lock_approval_csv(csv_path: &Path) -> Result<HeldFlock> {
    let parent = csv_path.parent().ok_or_else(|| {
        anyhow!(
            "approval list {} has no parent directory",
            csv_path.display()
        )
    })?;
    let name = csv_path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| anyhow!("approval list {} has no filename", csv_path.display()))?;
    let lock_path = parent.join(format!(".{name}.lock"));
    #[allow(clippy::disallowed_methods)]
    // host-open: a lock beside the person's approval list below HOME, opened read-write, which never waits on a pipe
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&lock_path)
        .with_context(|| format!("open dependency approval lock {}", lock_path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect dependency approval lock {}", lock_path.display()))?;
    let effective_uid = unsafe { libc::geteuid() };
    if !metadata.is_file() || metadata.uid() != effective_uid {
        bail!(
            "dependency approval lock {} must be a regular file owned by this account",
            lock_path.display()
        );
    }
    loop {
        match HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::DependencyApprovalsWrite,
        )
        .context("acquire dependency approvals write lock")?
        {
            Ok(guard) => {
                let _ = publish_lock_context(
                    guard.file(),
                    CrossProcessLockPurpose::DependencyApprovalsWrite,
                    LockMode::Exclusive,
                    LockProvenance::ExclusiveAcquisition,
                );
                return Ok(guard);
            }
            Err((interrupted, LockAttempt::Interrupted)) => file = interrupted,
            Err(_) => bail!("blocking dependency approvals write lock was not acquired"),
        }
    }
}

fn format_updated_csv(existing: &str, header: &str, new_row: &str) -> String {
    let mut output = String::with_capacity(existing.len() + header.len() + new_row.len() + 3);
    if existing.is_empty() {
        output.push_str(header);
        output.push('\n');
    } else {
        output.push_str(existing);
        if !output.ends_with('\n') {
            output.push('\n');
        }
    }
    output.push_str(new_row);
    output.push('\n');
    output
}

fn replace_csv_whole(path: &Path, content: &str) -> Result<()> {
    let mut replacing = seeddesk_atomic_file::Replacing::create_exact(path)
        .with_context(|| format!("stage replacement for {}", path.display()))?;
    replacing
        .write_all(content.as_bytes())
        .with_context(|| format!("write staged replacement for {}", path.display()))?;
    replacing
        .commit_synced()
        .with_context(|| format!("publish replacement for {}", path.display()))?;
    Ok(())
}

/// Append one young-release receipt to an existing `young-release-approvals.csv`.
/// Never creates a missing file. Returns `Ok(true)` if a row was appended, or
/// `Ok(false)` if an equivalent receipt was already present.
pub(super) fn append_young_release_approval(
    home: &Path,
    ecosystem: &str,
    name: &str,
    version: &str,
    sha256: &str,
    approved_at: &str,
) -> Result<bool> {
    validate_ecosystem(ecosystem)?;
    validate_package_name(name)?;
    validate_version(version)?;
    validate_sha256(sha256)?;
    validate_approved_at(approved_at)?;
    let Some((path, _)) = inspect_existing_csv(home, YOUNG_RELEASE_APPROVALS_FILE)? else {
        bail!(
            "approval list {} does not exist; young-release approvals are not enabled on this computer",
            seeddesk_core::sandbox::dependency_approvals_path_in(home)
                .join(YOUNG_RELEASE_APPROVALS_FILE)
                .display()
        );
    };
    let _lock = lock_approval_csv(&path)?;
    let Some((path, existing)) = inspect_existing_csv(home, YOUNG_RELEASE_APPROVALS_FILE)? else {
        bail!(
            "approval list {} no longer exists; refusing to create it",
            path.display()
        );
    };
    let receipts = parse_young_release_csv(&existing, &path)?;
    if receipts
        .iter()
        .any(|entry| entry.matches(ecosystem, name, version, sha256))
    {
        return Ok(false);
    }
    let row = format!("{ecosystem},{name},{version},{sha256},{approved_at}");
    let updated = format_updated_csv(&existing, YOUNG_RELEASE_HEADER, &row);
    replace_csv_whole(&path, &updated)?;
    Ok(true)
}

/// Appends one unestablished-crate receipt to an existing `unestablished-crate-approvals.csv`
/// without creating a missing file; returns `Ok(true)` if appended or `Ok(false)` if an equivalent
/// receipt already existed.
pub(super) fn append_unestablished_crate_approval(
    home: &Path,
    ecosystem: &str,
    name: &str,
    version: &str,
    sha256: &str,
    criteria: &str,
    approved_at: &str,
) -> Result<bool> {
    validate_ecosystem(ecosystem)?;
    validate_package_name(name)?;
    validate_version(version)?;
    validate_sha256(sha256)?;
    validate_criteria(criteria)?;
    validate_approved_at(approved_at)?;
    let Some((path, _)) = inspect_existing_csv(home, UNESTABLISHED_CRATE_APPROVALS_FILE)? else {
        bail!(
            "approval list {} does not exist; unestablished-crate approvals are not enabled on this computer",
            seeddesk_core::sandbox::dependency_approvals_path_in(home)
                .join(UNESTABLISHED_CRATE_APPROVALS_FILE)
                .display()
        );
    };
    let _lock = lock_approval_csv(&path)?;
    let Some((path, existing)) = inspect_existing_csv(home, UNESTABLISHED_CRATE_APPROVALS_FILE)?
    else {
        bail!(
            "approval list {} no longer exists; refusing to create it",
            path.display()
        );
    };
    let receipts = parse_unestablished_crate_csv(&existing, &path)?;
    if receipts
        .iter()
        .any(|entry| entry.same_entry(ecosystem, name, version, sha256, criteria))
    {
        return Ok(false);
    }
    let row = format!("{ecosystem},{name},{version},{sha256},{criteria},{approved_at}");
    let updated = format_updated_csv(&existing, UNESTABLISHED_CRATE_HEADER, &row);
    replace_csv_whole(&path, &updated)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn make_empty_list(home: &Path, filename: &str) -> PathBuf {
        let dir = seeddesk_core::sandbox::dependency_approvals_path_in(home);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(filename);
        seeddesk_atomic_file::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    #[test]
    fn header_written_on_first_append_no_second_header_and_repeat_is_harmless() {
        let home = tempfile::tempdir().unwrap();
        let young_path = make_empty_list(home.path(), YOUNG_RELEASE_APPROVALS_FILE);
        assert_eq!(
            read_young_release_approvals(home.path()).unwrap(),
            ApprovalFileState::Active(Vec::new())
        );

        let sha_a = "a".repeat(64);
        let sha_b = "b".repeat(64);
        assert!(append_young_release_approval(
            home.path(),
            "crates.io",
            "url",
            "2.5.9",
            &sha_a,
            "2026-12-04T05:00:00+01:00"
        )
        .unwrap());
        let after_first = fs::read_to_string(&young_path).unwrap();
        assert_eq!(
            after_first,
            format!(
                "{YOUNG_RELEASE_HEADER}\ncrates.io,url,2.5.9,{sha_a},2026-12-04T05:00:00+01:00\n"
            )
        );
        assert_eq!(fs::metadata(&young_path).unwrap().mode() & 0o777, 0o600);

        assert!(!append_young_release_approval(
            home.path(),
            "crates.io",
            "URL",
            "2.5.9",
            &sha_a,
            "2026-12-04T06:00:00+01:00"
        )
        .unwrap());
        assert_eq!(fs::read_to_string(&young_path).unwrap(), after_first);

        // Second distinct release writes no second header.
        assert!(append_young_release_approval(
            home.path(),
            "native",
            "xwayland",
            "24.1.15",
            &sha_b,
            "2026-12-04T06:05:00+01:00"
        )
        .unwrap());
        let after_second = fs::read_to_string(&young_path).unwrap();
        assert_eq!(after_second.matches(YOUNG_RELEASE_HEADER).count(), 1);
        let ApprovalFileState::Active(entries) = read_young_release_approvals(home.path()).unwrap()
        else {
            panic!("expected active young release list");
        };
        assert_eq!(entries.len(), 2);
        assert!(entries[0].matches("crates.io", "url", "2.5.9", &sha_a));
        assert!(entries[1].matches("native", "xwayland", "24.1.15", &sha_b));
        assert!(!entries[1].matches("native", "Xwayland", "24.1.15", &sha_b));

        let unest_path = make_empty_list(home.path(), UNESTABLISHED_CRATE_APPROVALS_FILE);
        assert!(append_unestablished_crate_approval(
            home.path(),
            "crates.io",
            "ocrs",
            "0.13.1",
            &sha_a,
            "safe-to-run",
            "2026-12-04T05:00:00+01:00"
        )
        .unwrap());
        assert!(!append_unestablished_crate_approval(
            home.path(),
            "crates.io",
            "ocrs",
            "0.13.1",
            &sha_a,
            "safe-to-run",
            "2026-12-04T05:10:00+01:00"
        )
        .unwrap());
        assert!(append_unestablished_crate_approval(
            home.path(),
            "crates.io",
            "ocrs",
            "0.13.1",
            &sha_a,
            "safe-to-deploy",
            "2026-12-04T05:11:00+01:00"
        )
        .unwrap());
        let unest_text = fs::read_to_string(&unest_path).unwrap();
        assert_eq!(unest_text.matches(UNESTABLISHED_CRATE_HEADER).count(), 1);
        let ApprovalFileState::Active(unest) =
            read_unestablished_crate_approvals(home.path()).unwrap()
        else {
            panic!("expected active unestablished list");
        };
        assert_eq!(unest.len(), 2);
        assert!(unest[0].matches(
            "crates.io",
            "ocrs",
            "0.13.1",
            &sha_a,
            &["safe-to-run".to_owned()]
        ));
        assert!(!unest[0].matches(
            "crates.io",
            "ocrs",
            "0.13.1",
            &sha_a,
            &["safe-to-deploy".to_owned()]
        ));
    }

    #[test]
    fn missing_file_is_absent_and_never_created() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            read_young_release_approvals(home.path()).unwrap(),
            ApprovalFileState::Absent
        );
        assert_eq!(
            read_unestablished_crate_approvals(home.path()).unwrap(),
            ApprovalFileState::Absent
        );
        let sha = "a".repeat(64);
        assert!(append_young_release_approval(
            home.path(),
            "crates.io",
            "url",
            "2.5.9",
            &sha,
            "2026-12-04T05:00:00+01:00"
        )
        .is_err());
        assert!(append_unestablished_crate_approval(
            home.path(),
            "crates.io",
            "ocrs",
            "0.13.1",
            &sha,
            "safe-to-run",
            "2026-12-04T05:00:00+01:00"
        )
        .is_err());
        assert!(!home.path().join(".local").exists());
    }

    #[test]
    fn unreadable_or_malformed_file_refuses() {
        let home = tempfile::tempdir().unwrap();
        let path = make_empty_list(home.path(), YOUNG_RELEASE_APPROVALS_FILE);
        let sha = "a".repeat(64);

        for bad in [
            "wrong,header\n",
            &format!(
                "{YOUNG_RELEASE_HEADER}\ncrates.io,url,2.5.9,not-a-sha,2026-12-04T05:00:00+01:00\n"
            ),
            &format!("{YOUNG_RELEASE_HEADER}\nunknown,url,2.5.9,{sha},2026-12-04T05:00:00+01:00\n"),
            &format!("{YOUNG_RELEASE_HEADER}\ncrates.io,url,2.5.9,{sha}\n"),
            &format!(
                "{YOUNG_RELEASE_HEADER}\n\ncrates.io,url,2.5.9,{sha},2026-12-04T05:00:00+01:00\n"
            ),
        ] {
            seeddesk_atomic_file::write(&path, bad.as_bytes()).unwrap();
            assert!(
                read_young_release_approvals(home.path()).is_err(),
                "must refuse malformed CSV: {bad:?}"
            );
            assert!(
                append_young_release_approval(
                    home.path(),
                    "crates.io",
                    "url",
                    "2.5.9",
                    &sha,
                    "2026-12-04T05:00:00+01:00"
                )
                .is_err(),
                "must refuse append over malformed CSV: {bad:?}"
            );
        }

        seeddesk_atomic_file::write(&path, [0xff, 0xfe]).unwrap();
        assert!(read_young_release_approvals(home.path()).is_err());

        let outside = home.path().join("outside.csv");
        seeddesk_atomic_file::write(&outside, b"").unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(read_young_release_approvals(home.path()).is_err());
        assert!(append_young_release_approval(
            home.path(),
            "crates.io",
            "url",
            "2.5.9",
            &sha,
            "2026-12-04T05:00:00+01:00"
        )
        .is_err());
    }

    #[test]
    fn two_writers_serialize_without_losing_either_receipt() {
        let home = tempfile::tempdir().unwrap();
        let path = make_empty_list(home.path(), YOUNG_RELEASE_APPROVALS_FILE);
        let barrier = Arc::new(Barrier::new(2));
        let home_a = home.path().to_path_buf();
        let home_b = home.path().to_path_buf();
        let barrier_a = Arc::clone(&barrier);
        let barrier_b = Arc::clone(&barrier);

        let writer_a = thread::spawn(move || {
            barrier_a.wait();
            for index in 0..8 {
                let sha = format!("{index:064x}");
                append_young_release_approval(
                    &home_a,
                    "crates.io",
                    &format!("crate-a-{index}"),
                    "1.0.0",
                    &sha,
                    "2026-12-04T05:00:00+01:00",
                )
                .unwrap();
            }
        });
        let writer_b = thread::spawn(move || {
            barrier_b.wait();
            for index in 0..8 {
                let sha = format!("{:064x}", index + 100);
                append_young_release_approval(
                    &home_b,
                    "crates.io",
                    &format!("crate-b-{index}"),
                    "1.0.0",
                    &sha,
                    "2026-12-04T05:00:00+01:00",
                )
                .unwrap();
            }
        });
        writer_a.join().unwrap();
        writer_b.join().unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches(YOUNG_RELEASE_HEADER).count(), 1);
        let ApprovalFileState::Active(entries) = read_young_release_approvals(home.path()).unwrap()
        else {
            panic!("expected active list");
        };
        assert_eq!(entries.len(), 16);
    }
}
