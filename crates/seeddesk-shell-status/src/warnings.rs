//! Warnings are collected off the render path: each source owns its snapshot (a failed refresh
//! keeps the last snapshot), and app warning files persist when apps are not running. Dismissed
//! source/key pairs stay hidden while published, then clear once a complete snapshot omits them.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

mod official_updates;
mod root_work;
mod rust_toolchain;
mod server_updates;
mod update_checks;

pub use official_updates::update_command as official_update_command;
pub use server_updates::{command as server_update_command, ServerUpgrade};

pub use update_checks::{publish as publish_update_checks, UpdateCheckFacts};

/// The test clock's step while simulating a packaging transaction.
#[cfg(test)]
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Slow 5-minute heartbeat for catching mirror-published upgrades when nothing changes locally;
/// user-initiated packaging actions are caught by `packaging_state`.
const PACKAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Minimum 3s settle delay between scans so per-package `apt upgrade` state rewrites do not spawn a
/// subprocess every second, while bounding the final post-change delay.
const PACKAGE_SETTLE_INTERVAL: Duration = Duration::from_secs(3);

/// Bounds on what every source together can make the shell retain and draw.
/// The badge can spell every possible count exactly, and the window scrolls
/// through the list instead of growing with it.
pub const MAX_WARNINGS: usize = 999;
const MAX_WARNING_KEY_CHARS: usize = 160;
const MAX_WARNING_TITLE_CHARS: usize = 120;
const MAX_WARNING_DETAIL_CHARS: usize = 240;
/// The longest section name a row may ask its application to show. A section
/// is one word of the application's own vocabulary, not text anybody reads.
const MAX_WARNING_SECTION_CHARS: usize = 64;

const DEPENDENCY_SOURCE: &str = "seeddesk-dependencies";
/// The key prefix of the security-fix notice row, which offers nothing.
const SECURITY_NOTICE_PREFIX: &str = "security:";
const DEPENDENCY_NOTICE_PATH: &str = ".local/state/seeddesk/dependency-updates.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    source: String,
    key: String,
    pub title: String,
    pub detail: String,
    /// A dated check that was switched off. Keep this context when several
    /// independently checked updates share one offer.
    update_check_note: Option<String>,
    /// Application icon and click target for this warning; `None` for non-application sources such
    /// as machine-wide pending upgrades.
    pub application: Option<String>,
    /// The asset repository whose sandboxed app raised this concern, when read
    /// from its `by-repository/<repository>/<id>` folder. `None` for apps that
    /// write flat files and for non-application sources.
    repository: Option<String>,
    /// Whether a press on the row deletes it, exactly as its close mark does,
    /// instead of opening the application that raised it. An application asks
    /// for this when looking at the row is all the dealing with it there is.
    pub dismiss_on_press: bool,
    /// The section of its application a press on the row opens, when the
    /// application named one: the window it already has is brought to the
    /// front and asked to show that section, as a bar button's press does.
    pub section: Option<String>,
    /// The Gate Runner Server whose waiting package upgrades this row counts,
    /// which a press on it opens SeedTerm to upgrade.
    server_upgrade: Option<ServerUpgrade>,
    official_press: OfficialPress,
}

/// What a press on an official update row does: prepare the merge chat, open
/// SeedTerm with `make update` in a checkout without commits of its own, or
/// nothing, on a computer that cannot run the checks a merge needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum OfficialPress {
    #[default]
    Chat,
    Terminal(std::path::PathBuf),
    Refused,
}

/// Compact source-owned identity (not an auth boundary): keeps provider text out of durable shell
/// state within its byte bound and preserves dismissals across wording changes until a complete
/// snapshot omits it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WarningIdentity(String);

impl WarningIdentity {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether an identity decoded out of the desktop's durable state obeys
    /// the exact lowercase form produced here.
    pub fn is_valid(&self) -> bool {
        let (digest, source) = self
            .0
            .split_once('.')
            .map_or((self.0.as_str(), None), |(d, s)| (d, Some(s)));
        digest.len() == 32
            && source.is_none_or(|s| {
                s.len() == 16
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
    fn digest(&self) -> &str {
        self.0.split('.').next().unwrap_or("")
    }
    fn source(&self) -> Option<&str> {
        self.0.split_once('.').map(|(_, s)| s)
    }
}

// Old durable identities store only the digest, so equality ignores the source suffix.
impl PartialEq for WarningIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.digest() == other.digest()
    }
}
impl Eq for WarningIdentity {}
impl PartialOrd for WarningIdentity {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for WarningIdentity {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.digest().cmp(other.digest())
    }
}

fn source_identity(source: &str) -> String {
    let mut digest = 0xcbf2_9ce4_8422_2325u64;
    for byte in b"seeddesk-warning-source\0"
        .iter()
        .copied()
        .chain(source.bytes())
    {
        digest = (digest ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    }
    format!("{digest:016x}")
}

/// Rows and the sources whose answers can resolve an absent row. Pending,
/// failed and incomplete fallback answers must not clear durable deletions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarningSnapshot {
    rows: Vec<Warning>,
    answered: BTreeSet<String>,
    present: BTreeSet<WarningIdentity>,
}
impl WarningSnapshot {
    pub fn answered(
        rows: Vec<Warning>,
        sources: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Self {
        Self {
            present: rows.iter().map(Warning::identity).collect(),
            rows,
            answered: sources
                .into_iter()
                .map(|s| source_identity(s.as_ref()))
                .collect(),
        }
    }
    pub fn applications_complete(&self) -> bool {
        self.answered.contains(&source_identity(APPLICATION_SOURCE))
    }
    pub fn reconcile_deletions(
        &self,
        deleted: &BTreeSet<WarningIdentity>,
    ) -> BTreeSet<WarningIdentity> {
        deleted
            .iter()
            .filter_map(|identity| {
                self.present.get(identity).cloned().or_else(|| {
                    identity
                        .source()
                        .is_none_or(|source| !self.answered.contains(source))
                        .then(|| identity.clone())
                })
            })
            .collect()
    }
}
impl std::ops::Deref for WarningSnapshot {
    type Target = [Warning];
    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}
#[cfg(any(test, feature = "test-support"))]
impl From<Vec<Warning>> for WarningSnapshot {
    fn from(rows: Vec<Warning>) -> Self {
        let answered = rows
            .iter()
            .map(|row| source_identity(&row.source))
            .collect();
        Self {
            present: rows.iter().map(Warning::identity).collect(),
            rows,
            answered,
        }
    }
}

impl Warning {
    /// One retained shell concern, cleared only by recovery of its saved file.
    pub fn saved_settings(reason: &str) -> Self {
        let prefix = "SeedDesk started with default settings and keeps the saved file unchanged. Changes you make now work but are not saved. ";
        let suffix = " Press to try reading it again.";
        let budget = MAX_WARNING_DETAIL_CHARS
            .saturating_sub(prefix.chars().count() + suffix.chars().count());
        let reason: String = reason.chars().take(budget).collect();
        Self::new(
            "seeddesk-saved-settings",
            "unreadable",
            "Saved desktop settings could not be read",
            &format!("{prefix}{reason}{suffix}"),
        )
        .unwrap()
    }
    pub fn is_saved_settings(&self) -> bool {
        self.source == "seeddesk-saved-settings" && self.key == "unreadable"
    }

    /// One retained shell concern shown while background-work resource control
    /// is unavailable and heavy builds/gates are paused. Cleared only when the
    /// broker's Retry action adopts a valid background-work control group.
    pub fn background_work_unavailable(reason: &str) -> Self {
        let prefix = "Heavy builds and gates are paused so they cannot starve the desktop. ";
        let suffix = " Press to retry.";
        let budget = MAX_WARNING_DETAIL_CHARS
            .saturating_sub(prefix.chars().count() + suffix.chars().count());
        let reason: String = reason.chars().take(budget).collect();
        Self::new(
            "seeddesk-background-work",
            "unavailable",
            "Background work protection is unavailable",
            &format!("{prefix}{reason}{suffix}"),
        )
        .unwrap()
    }
    pub fn is_background_work_unavailable(&self) -> bool {
        self.source == "seeddesk-background-work" && self.key == "unavailable"
    }
    pub fn is_spawner_background_unavailable(&self) -> bool {
        self.source == "seeddesk-spawner" && self.key == "background-unavailable"
    }

    /// Builds a bounded single-line warning (rejecting empty identity or title); prevents
    /// repo/remote provider text from bloating desktop state or injecting control characters.
    fn new(source: &str, key: &str, title: &str, detail: &str) -> Option<Self> {
        let source = bounded_line(source, MAX_WARNING_KEY_CHARS);
        let key = bounded_line(key, MAX_WARNING_KEY_CHARS);
        let title = bounded_line(title, MAX_WARNING_TITLE_CHARS);
        let detail = bounded_line(detail, MAX_WARNING_DETAIL_CHARS);
        (!source.is_empty() && !key.is_empty() && !title.is_empty()).then_some(Self {
            source,
            key,
            title,
            detail,
            update_check_note: None,
            application: None,
            repository: None,
            dismiss_on_press: false,
            section: None,
            server_upgrade: None,
            official_press: OfficialPress::Chat,
        })
    }

    /// Scopes deduplication identity to `application` (cross-app collisions stay separate;
    /// intra-app duplicates collapse). Invalid `section` tokens fall back to just opening the app.
    fn for_application(
        application: &str,
        repository: Option<&str>,
        key: &str,
        title: &str,
        detail: &str,
        press: DocumentPress,
        section: Option<&str>,
    ) -> Option<Self> {
        let mut warning = Self::new(
            APPLICATION_SOURCE,
            &format!("{application}/{key}"),
            title,
            detail,
        )?;
        warning.application = Some(application.to_owned());
        warning.repository = repository.map(str::to_owned);
        warning.dismiss_on_press = press == DocumentPress::Dismiss;
        warning.section = section
            .filter(|section| {
                (1..=MAX_WARNING_SECTION_CHARS).contains(&section.len())
                    && section.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            })
            .map(str::to_owned);
        Some(warning)
    }

    pub fn repository(&self) -> Option<&str> {
        self.repository.as_deref()
    }

    /// Returns `(application, key)` for reporting dismissals back to the owning app, stripping the
    /// list-wide uniqueness prefix from `key`.
    pub fn application_key(&self) -> Option<(&str, &str)> {
        let application = self.application.as_deref()?;
        let key = self
            .key
            .strip_prefix(application)
            .and_then(|key| key.strip_prefix('/'))?;
        (!key.is_empty()).then_some((application, key))
    }

    pub fn server_package_upgrade(&self) -> Option<&ServerUpgrade> {
        self.server_upgrade.as_ref()
    }

    /// Recognizes native package upgrade rows by stable `source` identity rather than title/detail
    /// wording so clicking opens the update command.
    pub fn is_package_upgrade(&self) -> bool {
        seeddesk_core::host_profiles::Backend::is_update_source(&self.source)
    }

    /// Returns the newer stable Rust release offered by this row (recognized by `source` rather
    /// than wording) to prepare its upgrade chat.
    pub fn rust_toolchain_upgrade(&self) -> Option<&str> {
        (self.source == rust_toolchain::SOURCE && self.key != update_checks::OUT_OF_DATE_KEY)
            .then_some(self.key.as_str())
    }

    /// Returns the dependency update offer key, excluding stale-check and `security:` rows:
    /// releases younger than 30 days require explicit chat approval, never a row press.
    pub fn dependency_update_key(&self) -> Option<&str> {
        (self.source == DEPENDENCY_SOURCE
            && self.key != update_checks::OUT_OF_DATE_KEY
            && !self.key.starts_with(SECURITY_NOTICE_PREFIX))
        .then_some(self.key.as_str())
    }

    /// The exact official update this row offers, separate from dependency
    /// upgrades and from failed or stale official checks.
    /// A checkout without commits of its own offers a terminal instead.
    pub fn official_update_key(&self) -> Option<&str> {
        (self.source == official_updates::SOURCE
            && self.key.starts_with("official:")
            && self.official_press == OfficialPress::Chat)
            .then_some(self.key.as_str())
    }

    /// The checkout whose official update a press on this row takes with
    /// `make update` in SeedTerm: one with no commits of its own.
    pub fn official_fast_forward(&self) -> Option<&std::path::Path> {
        match &self.official_press {
            OfficialPress::Terminal(checkout)
                if self.source == official_updates::SOURCE && self.key.starts_with("official:") =>
            {
                Some(checkout)
            }
            _ => None,
        }
    }

    pub fn identity(&self) -> WarningIdentity {
        // Non-cryptographic FNV-1a; NUL separates source and key unambiguously since bounded_line
        // strips control chars.
        const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
        const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
        let mut digest = OFFSET;
        for byte in b"seeddesk-warning\0"
            .iter()
            .copied()
            .chain(self.source.bytes())
            .chain(std::iter::once(0))
            .chain(self.key.bytes())
        {
            digest ^= u128::from(byte);
            digest = digest.wrapping_mul(PRIME);
        }
        if let Some(repository) = &self.repository {
            for byte in std::iter::once(0).chain(repository.bytes()) {
                digest ^= u128::from(byte);
                digest = digest.wrapping_mul(PRIME);
            }
        }
        WarningIdentity(format!("{digest:032x}.{}", source_identity(&self.source)))
    }
}

/// Collapses whitespace and control characters into ordinary spaces, then
/// cuts on a character boundary.  This is intentionally shared by every
/// provider rather than left to whichever one happened to arrive first.
fn bounded_line(text: &str, limit: usize) -> String {
    let mut line = String::new();
    let mut separated = true;
    let mut length = 0;
    for character in text.chars() {
        if character.is_whitespace() || character.is_control() {
            separated = true;
            continue;
        }
        if separated && !line.is_empty() {
            if length == limit {
                break;
            }
            line.push(' ');
            length += 1;
        }
        if length == limit {
            break;
        }
        line.push(character);
        length += 1;
        separated = false;
    }
    line
}

trait Provider {
    /// A stable identifier used only to retain this provider's last successful
    /// snapshot and to deduplicate its rows.
    fn id(&self) -> &'static str;
    /// Returns None while still pending (distinct from Some(vec![]) so standing warnings are
    /// preserved).
    fn scan(&mut self) -> Result<Option<Vec<Warning>>>;
    /// A background package refresh may remain pending while other concerns
    /// change. Its last snapshot stands, but it never holds their publication.
    fn blocks_publication(&self) -> bool {
        true
    }
    fn resolves_absence(&self) -> bool {
        true
    }
}

struct PackageUpdates {
    backend: Option<UpdateBackend>,
    requested: bool,
    worker: Option<PackageWorker>,
    resolves_absence: bool,
}

struct PackageWorker {
    requests: SyncSender<()>,
    results: Receiver<Result<seeddesk_core::host_profiles::PackageUpdateSnapshot>>,
}

impl PackageUpdates {
    fn new(backend: Option<UpdateBackend>) -> Self {
        Self {
            backend,
            requested: false,
            worker: None,
            resolves_absence: true,
        }
    }
    fn background(&self) -> bool {
        self.backend
            .is_some_and(|backend| backend.update_scan().background)
    }
    fn request(&mut self) {
        self.requested = true;
    }
}

type UpdateBackend = seeddesk_core::host_profiles::Backend;

fn update_backend_at(root: &Path) -> Option<UpdateBackend> {
    UpdateBackend::all().iter().copied().find(|backend| {
        backend.database().present_at(root) && {
            let program = root.join(backend.update_scan().program.trim_start_matches('/'));
            std::fs::metadata(program).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        }
    })
}

#[cfg(not(test))]
fn selected_update_backend() -> Option<UpdateBackend> {
    #[cfg(feature = "test-support")]
    if let Some(backend) = TEST_UPDATE_BACKEND.get() {
        return Some(backend);
    }
    static BACKEND: OnceLock<Option<UpdateBackend>> = OnceLock::new();
    *BACKEND.get_or_init(|| update_backend_at(Path::new("/")))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_UPDATE_BACKEND: std::cell::Cell<Option<UpdateBackend>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn selected_update_backend() -> Option<UpdateBackend> {
    TEST_UPDATE_BACKEND.get()
}

#[cfg(any(test, feature = "test-support"))]
pub struct HeldPackageBackend(Option<UpdateBackend>);

#[cfg(any(test, feature = "test-support"))]
impl Drop for HeldPackageBackend {
    fn drop(&mut self) {
        TEST_UPDATE_BACKEND.set(self.0);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn hold_package_backend(backend: seeddesk_core::host_profiles::Backend) -> HeldPackageBackend {
    HeldPackageBackend(TEST_UPDATE_BACKEND.replace(Some(backend)))
}

/// Editable text, with no newline: only the person's Enter submits it.
pub fn package_update_command() -> &'static str {
    selected_update_backend().map_or("", UpdateBackend::update_command)
}

#[derive(Deserialize)]
struct DependencyDocument {
    schema: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    notice: Option<DependencyNotice>,
    /// The notice of young releases that fix an advisory naming a version
    /// SeedDesk is on: its own row, which informs and offers nothing.
    #[serde(default)]
    security: Option<DependencyNotice>,
    /// When the scan last succeeded, in seconds since the epoch.
    #[serde(default)]
    checked_unix: Option<f64>,
    /// Legacy scans omitting this field (None) covered SeedDesk's own sources.
    #[serde(default)]
    seeddesk: Option<bool>,
}

#[derive(Deserialize)]
struct DependencyNotice {
    key: String,
    detail: String,
    /// The security notice's own title, which it states when it names
    /// locked crates with a known advisory.
    #[serde(default)]
    title: Option<String>,
}

struct HostKernelSettings;

struct PrivilegedService;

impl Provider for PrivilegedService {
    fn id(&self) -> &'static str {
        "seeddesk-privileged"
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        // A sealed headless session controls its simulated host service.
        // Only fault-injection generations accept this fixture; release
        // generations always authenticate the installed root service.
        #[cfg(feature = "fault-injection")]
        if let Some(path) = std::env::var_os("SEEDDESK_TEST_PRIVILEGED_SERVICE_READY") {
            let ready = std::fs::read(path).is_ok_and(|bytes| bytes == b"1\n");
            return Ok(Some(privileged_service_warning(ready)));
        }
        // SAFETY: geteuid reads this desktop process's Unix identity.
        let ready = seeddesk_core::privileged_service::ready_for(unsafe { libc::geteuid() });
        Ok(Some(privileged_service_warning(ready)))
    }
}

fn privileged_service_warning(ready: bool) -> Vec<Warning> {
    (!ready)
        .then(|| {
            Warning::new(
                "seeddesk-privileged",
                "host-installation",
                "Background protection, process priority and disk accounting need host setup",
                seeddesk_core::privileged_service::REPAIR,
            )
        })
        .flatten()
        .into_iter()
        .collect()
}

struct Spawner;

/// Warns when root holds `seeddesk_core::clock::held` (via kernel cmdline and file), which suspends
/// login and desktop hang timeouts.
struct TestClock;

const TEST_CLOCK_SOURCE: &str = "test-clock";

impl Provider for TestClock {
    fn id(&self) -> &'static str {
        TEST_CLOCK_SOURCE
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        Ok(Some(test_clock_warning(
            &seeddesk_core::clock::held::state(),
        )))
    }
}

fn test_clock_warning(state: &seeddesk_core::clock::held::State) -> Vec<Warning> {
    if !state.is_on() {
        return Vec::new();
    }
    Warning::new(
        TEST_CLOCK_SOURCE,
        "held",
        "Test clock on: SeedDesk will not end a login or desktop that hangs",
        &seeddesk_core::clock::held::switch_off_notice(),
    )
    .into_iter()
    .collect()
}

struct AccountRecovery {
    layout: Option<seeddesk_core::locations::RuntimeLocations>,
}
impl Provider for AccountRecovery {
    fn id(&self) -> &'static str {
        "account-recovery"
    }
    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        let Some(layout) = &self.layout else {
            return Ok(Some(Vec::new()));
        };
        let path = layout
            .resolve(seeddesk_core::locations::STATE_DIRECTORY)
            .join(seeddesk_core::locations::ACCOUNT_RECOVERY_NOTICE_NAME);
        let Some(bytes) = read_notice(&path, 4096)? else {
            return Ok(Some(Vec::new()));
        };
        seeddesk_core::runtime_trust::verify_entry(
            layout,
            &path,
            seeddesk_core::runtime_trust::RuntimeEntry::RegularFile,
        )?;
        Ok(Some(account_recovery_warning(&bytes)?))
    }
}
fn account_recovery_warning(bytes: &[u8]) -> Result<Vec<Warning>> {
    let notice: serde_json::Value = serde_json::from_slice(bytes)?;
    anyhow::ensure!(notice["schema"] == 1, "unsupported account recovery notice");
    let id = notice["id"]
        .as_str()
        .context("account recovery notice has no identity")?;
    anyhow::ensure!(
        seeddesk_core::session_provenance::valid_id(id),
        "invalid account recovery notice identity"
    );
    let reason = notice["reason"]
        .as_str()
        .context("account recovery notice has no reason")?;
    // A login that could not start names itself; recovery that stopped is the
    // notice's original subject.
    let title = match notice.get("title") {
        None => "SeedDesk stopped after repeated desktop failures",
        Some(title) => title
            .as_str()
            .context("account recovery notice has an invalid title")?,
    };
    let mut warning = Warning::new("account-recovery", id, title, reason)
        .context("account recovery notice is empty")?;
    warning.dismiss_on_press = true;
    Ok(vec![warning])
}
impl Provider for Spawner {
    fn id(&self) -> &'static str {
        "seeddesk-spawner"
    }
    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        Ok(Some(spawner_warnings(
            seeddesk_core::spawner::health(),
            seeddesk_core::spawner::background_start_notice(),
        )))
    }
}
fn spawner_warnings(
    health: Option<seeddesk_core::spawner::Health>,
    background: Option<String>,
) -> Vec<Warning> {
    let mut warnings = spawner_warning(health);
    if let Some(reason) = background {
        warnings.extend(Warning::new(
            "seeddesk-spawner",
            "background-unavailable",
            "Background jobs could not start",
            &reason,
        ));
    }
    warnings
}
const SPAWNER_SOURCE: &str = "seeddesk-spawner";

/// Only failures of the root part's login records are rows. An installed
/// update never is: the running login takes it in place, and what only a new
/// login prepares arrives with the next one, so nobody is asked to log out.
fn spawner_warning(health: Option<seeddesk_core::spawner::Health>) -> Vec<Warning> {
    use seeddesk_core::spawner::Health;
    let (key,title,detail) = match health {
        Some(Health::NextLoginIncompatible) => ("next-login-incompatible","The next SeedDesk login needs an updated build","The host part installed with sudo make run-fast no longer starts this build. Run make run-fast now; otherwise the next login can start only from your checkout's kept build, if it has one."),
        Some(Health::Crashed) => ("component-crashed","This login's session supervisor stopped unexpectedly","SeedDesk can no longer restart or recover itself in this login. Log out and in."),
        Some(Health::Unavailable) => ("component-unavailable","SeedDesk's login record is unavailable","Its root part could not record how it prepared this login. Repair host setup with sudo make run-fast then log out and in."),
        None => return Vec::new(),
    };
    Warning::new(SPAWNER_SOURCE, key, title, detail)
        .into_iter()
        .collect()
}

struct HostPowerAccess;

const HOST_POWER_FILES: [&str; 4] = [
    seeddesk_core::locations::HOST_POWER_CONFIGURATION_RELATIVE_PATH,
    seeddesk_core::locations::HOST_POWER_ATOMIC_FILE_RELATIVE_PATH,
    seeddesk_core::locations::HOST_POWER_LOCK_CONTEXT_RELATIVE_PATH,
    seeddesk_core::locations::HOST_POWER_POLKIT_RULE_RELATIVE_PATH,
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostPowerAccount {
    version: u32,
    user: String,
    uid: u32,
}

fn power_account_matches(bytes: Option<&[u8]>, uid: u32) -> bool {
    bytes
        .and_then(|bytes| serde_json::from_slice::<HostPowerAccount>(bytes).ok())
        .is_some_and(|account| {
            account.version == 1 && account.uid == uid && uid != 0 && !account.user.is_empty()
        })
}

impl Provider for HostPowerAccess {
    fn id(&self) -> &'static str {
        "seeddesk-host-power-access"
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        // SAFETY: geteuid reads this desktop process's Unix identity.
        let uid = unsafe { libc::geteuid() };
        // Only a fault-injection generation accepts the sealed session's own
        // host fixture. Production always reads the installed root-owned files.
        #[cfg(feature = "fault-injection")]
        let fixture = std::env::var_os("SEEDDESK_TEST_HOST_POWER_ROOT");
        #[cfg(not(feature = "fault-injection"))]
        let fixture = None::<std::ffi::OsString>;
        let root = fixture.as_deref().map_or(Path::new("/"), Path::new);
        let package_owner = if fixture.is_some() { uid } else { 0 };
        Ok(Some(host_power_warning(host_power_ready_at(
            root,
            uid,
            package_owner,
        ))))
    }
}

/// Whether the host package that lets this account shut down and restart the
/// computer is installed for it. Brightness and sleep need no package: logind
/// answers the account's own requests under the host's policy.
fn host_power_ready_at(root: &Path, uid: u32, package_owner: u32) -> bool {
    let account = read_notice(&root.join(HOST_POWER_FILES[0]), 4096);
    account
        .as_ref()
        .ok()
        .is_some_and(|bytes| power_account_matches(bytes.as_deref(), uid))
        && HOST_POWER_FILES.iter().all(|path| {
            std::fs::symlink_metadata(root.join(path)).is_ok_and(|metadata| {
                metadata.is_file()
                    && metadata.uid() == package_owner
                    && metadata.mode() & 0o022 == 0
            })
        })
}

fn host_power_warning(ready: bool) -> Vec<Warning> {
    if ready {
        return Vec::new();
    }
    Warning::new(
        "seeddesk-host-power-access",
        "install-account-permissions",
        "SeedDesk power permissions need host setup",
        "Run sudo make run-fast so SeedDesk can shut down and restart this computer for you.",
    )
    .into_iter()
    .collect()
}

impl Provider for HostKernelSettings {
    fn id(&self) -> &'static str {
        "seeddesk-host-kernel-settings"
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        // Only `fault-injection` builds accept `SEEDDESK_TEST_HOST_KERNEL_ROOT`; production never
        // allows an env override for host-policy warnings.
        #[cfg(feature = "fault-injection")]
        if let Some(root) = std::env::var_os("SEEDDESK_TEST_HOST_KERNEL_ROOT") {
            return Ok(Some(host_kernel_warning(
                seeddesk_core::resource_control::host_io_cost_warning_at(Path::new(&root))
                    .as_deref(),
            )));
        }
        Ok(Some(host_kernel_warning(
            seeddesk_core::resource_control::host_io_cost_warning().as_deref(),
        )))
    }
}

fn host_kernel_warning(issue: Option<&str>) -> Vec<Warning> {
    issue
        .and_then(|_| {
            Warning::new(
                "seeddesk-host-kernel-settings",
                "nvme-io-cost",
                "Background jobs can delay disk access: NVMe protection needs repair",
                seeddesk_core::resource_control::HOST_KERNEL_SETTINGS_REPAIR,
            )
        })
        .into_iter()
        .collect()
}

struct Dependencies;

impl Dependencies {
    fn read(home: &Path, at: &update_checks::Circumstances) -> Result<Vec<Warning>> {
        update_checks::current_rows(
            update_checks::Check::Dependencies,
            &home.join(DEPENDENCY_NOTICE_PATH),
            256 * 1024,
            at,
            |bytes| dependency_warnings_for(bytes, at.maintainer_mode),
        )
        .context("read the dependency notice")
    }
}

impl Provider for Dependencies {
    fn id(&self) -> &'static str {
        DEPENDENCY_SOURCE
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        let Some(home) = session_home() else {
            return Ok(None);
        };
        Self::read(home, &update_checks::Circumstances::of(home)).map(Some)
    }
}

/// Reads one notice the Mutator's background scan wrote for this desktop:
/// a regular file, never through a link, within `limit` bytes. No notice yet
/// is `None`, which reads as nothing to say.
fn read_notice(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    Ok(read_dated_notice(path, limit)?.map(|(bytes, _)| bytes))
}

/// [`read_notice`], with when the file was last written, in seconds since
/// the epoch.
fn read_dated_notice(path: &Path, limit: u64) -> Result<Option<(Vec<u8>, u64)>> {
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("the notice is not a regular file");
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("the notice exceeds its byte limit");
    }
    Ok(Some((bytes, u64::try_from(metadata.mtime()).unwrap_or(0))))
}

/// The offer a dependency notice makes, and when its scan last succeeded,
/// as Maintainer Mode sees it.
#[cfg(test)]
fn dependency_warnings(bytes: &[u8]) -> Result<(Vec<Warning>, update_checks::Checked)> {
    dependency_warnings_for(bytes, true)
}

/// Without `maintainer_mode`, scans covering SeedDesk's own sources emit no offer; an
/// asset-repository-only scan replaces them within minutes.
fn dependency_warnings_for(
    bytes: &[u8],
    maintainer_mode: bool,
) -> Result<(Vec<Warning>, update_checks::Checked)> {
    let document: DependencyDocument = serde_json::from_slice(bytes)?;
    if document.schema != 1 {
        bail!("unsupported dependency notice schema");
    }
    let checked = update_checks::Checked::stated(document.checked_unix.map(Some));
    let mut rows = Vec::new();
    let covered_seeddesk = document.seeddesk.unwrap_or(true);
    if !maintainer_mode && covered_seeddesk {
        return Ok((rows, checked));
    }
    for (notice, title, ordinary) in [
        (
            document.notice,
            if covered_seeddesk {
                "SeedDesk updates available"
            } else {
                ASSET_UPDATES_TITLE
            },
            true,
        ),
        (
            document.security,
            "Security fixes SeedDesk would otherwise wait 30 days for",
            false,
        ),
    ] {
        let Some(notice) = notice else {
            continue;
        };
        let title = notice.title.as_deref().unwrap_or(title);
        if notice.key.len() != 32 || !WarningIdentity(notice.key.clone()).is_valid() {
            bail!("invalid dependency notice identity");
        }
        rows.extend(Warning::new(
            DEPENDENCY_SOURCE,
            &if ordinary {
                format!("updates:{}:-", notice.key)
            } else {
                format!("{SECURITY_NOTICE_PREFIX}{}", notice.key)
            },
            title,
            &notice.detail,
        ));
    }
    Ok((rows, checked))
}

const ASSET_UPDATES_TITLE: &str = "Updates available for your asset repositories' apps";

/// Merges dependency and Rust offers into one row whose key encodes both (reviving dismissals if
/// either changes and validating exact offers on click); security and stale-check rows stay
/// separate.
fn combine_project_updates(rows: &mut Vec<Warning>) {
    let dependency = rows
        .iter()
        .position(|row| row.source == DEPENDENCY_SOURCE && row.key.starts_with("updates:"));
    let rust = rows
        .iter()
        .position(|row| row.rust_toolchain_upgrade().is_some());
    if dependency.is_none() && rust.is_none() {
        return;
    }
    let dependency_key = dependency.map_or("-", |index| {
        rows[index]
            .key
            .strip_prefix("updates:")
            .unwrap()
            .strip_suffix(":-")
            .unwrap()
    });
    let release = rust.map_or("-", |index| rows[index].key.as_str());
    let detail = match (dependency, rust) {
        (Some(_), Some(index)) => format!(
            "Dependency updates are available. {}. Open the update chat in Mutator to apply both automatically.",
            rows[index].title,
        ),
        (Some(index), None) => rows[index].detail.clone(),
        (None, Some(index)) => format!(
            "{}. Open the update chat in Mutator to apply available updates automatically.",
            rows[index].title,
        ),
        (None, None) => unreachable!(),
    };
    let notes = dependency
        .into_iter()
        .chain(rust)
        .filter_map(|index| rows[index].update_check_note.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    let detail = if notes.is_empty() {
        detail
    } else {
        format!("{notes} {detail}")
    };
    // Only a Rust release makes it SeedDesk's update; a dependency notice
    // alone keeps the title its scan's coverage gave it.
    let title = match (dependency, rust) {
        (Some(index), None) => rows[index].title.clone(),
        _ => "SeedDesk updates available".to_owned(),
    };
    let combined = Warning::new(
        DEPENDENCY_SOURCE,
        &format!("updates:{dependency_key}:{release}"),
        &title,
        &detail,
    )
    .expect("an update has an identity and title");
    let first = dependency.into_iter().chain(rust).min().unwrap();
    let mut index = 0;
    rows.retain(|_| {
        let keep = Some(index) != dependency && Some(index) != rust;
        index += 1;
        keep
    });
    rows.insert(first, combined);
}

impl Provider for PackageUpdates {
    fn id(&self) -> &'static str {
        self.backend
            .map_or("package-updates-unavailable", UpdateBackend::update_source)
    }

    fn blocks_publication(&self) -> bool {
        !self.background()
    }
    fn resolves_absence(&self) -> bool {
        self.resolves_absence
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        let Some(backend) = self.backend else {
            return Ok(Some(Vec::new()));
        };
        let scan = backend.update_scan();
        if !self.background() {
            if std::fs::symlink_metadata(scan.program)
                .is_err_and(|error| error.kind() == ErrorKind::NotFound)
            {
                return Ok(Some(Vec::new()));
            }
            return Ok(Some(package_warnings(backend, backend.scan_updates()?)));
        }
        if self.worker.is_none() {
            let Some(home) = session_home() else {
                return Ok(None);
            };
            let cache = home.join(".cache");
            let (requests, requested) = mpsc::sync_channel(1);
            let (finished, results) = mpsc::channel();
            std::thread::Builder::new()
                .name("seeddesk-package-updates".to_owned())
                .spawn(move || {
                    // Answer from disk before the first request can download.
                    if finished
                        .send(backend.scan_update_snapshot_cached(&cache, false))
                        .is_err()
                    {
                        return;
                    }
                    wake_collector();
                    while requested.recv().is_ok() {
                        if finished
                            .send(backend.scan_update_snapshot_cached(&cache, true))
                            .is_err()
                        {
                            break;
                        }
                        wake_collector();
                    }
                })
                .context("start package update worker")?;
            self.worker = Some(PackageWorker { requests, results });
        }
        let worker = self.worker.as_ref().expect("package update worker");
        if self.requested {
            match worker.requests.try_send(()) {
                Ok(()) | Err(TrySendError::Full(())) => self.requested = false,
                Err(TrySendError::Disconnected(())) => {
                    self.worker = None;
                    bail!("package update worker stopped")
                }
            }
        }
        match worker.results.try_recv() {
            Ok(updates) => {
                let updates = updates?;
                self.resolves_absence = updates.resolves_absence;
                Ok(Some(package_warnings(backend, updates.updates)))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.worker = None;
                self.requested = true;
                bail!("package update worker stopped")
            }
        }
    }
}

/// Collapses all native package upgrades into one row whose key encodes the exact upgrade set,
/// keeping a dismissal until a new release joins.
fn package_warnings(
    backend: UpdateBackend,
    updates: Vec<seeddesk_core::host_profiles::PackageUpdate>,
) -> Vec<Warning> {
    if updates.is_empty() {
        return Vec::new();
    }
    let held = updates.iter().filter(|update| update.held).count();
    let mut notes = Vec::new();
    if held > 0 {
        notes.push(format!("{held} held back by package configuration"));
    }
    let mut sources = updates
        .iter()
        .map(|update| update.notice_source)
        .filter(|source| !source.is_empty())
        .collect::<Vec<_>>();
    sources.dedup();
    notes.extend(sources.into_iter().map(str::to_owned));
    let names = updates
        .iter()
        .map(|update| update.package.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let (title, detail) = package_row_text(updates.len(), &names, names.len(), &notes);
    let mut digest = 0xcbf2_9ce4_8422_2325u64;
    let mut keys = updates
        .iter()
        .map(|update| (update.key.as_str(), update.available.as_str()))
        .collect::<Vec<_>>();
    keys.sort_unstable();
    for (key, available) in keys {
        for byte in key.bytes().chain([0]).chain(available.bytes()).chain([0]) {
            digest = (digest ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
    Warning::new(
        backend.update_source(),
        &format!("upgrades:{digest:016x}"),
        &title,
        &detail,
    )
    .into_iter()
    .collect()
}

fn package_row_text(
    total: usize,
    names: &[&str],
    name_count: usize,
    notes: &[String],
) -> (String, String) {
    let title = if total == 1 {
        "1 package update is ready to install".to_owned()
    } else {
        format!("{total} package updates are ready to install")
    };
    let suffix = notes
        .iter()
        .map(|note| format!("; {note}"))
        .collect::<String>();
    let budget = MAX_WARNING_DETAIL_CHARS.saturating_sub(suffix.chars().count());
    // Name as many packages as fit beside the notes, then count the rest.
    // Each name is accepted only with room for the count that may follow it.
    let mut listed = String::new();
    let mut shown = 0;
    for name in names {
        let separator = if shown == 0 { "" } else { ", " };
        let rest = name_count.saturating_sub(shown + 1);
        let tail = if rest > 0 {
            format!(" and {rest} more")
        } else {
            String::new()
        };
        if listed.chars().count() + separator.len() + name.chars().count() + tail.chars().count()
            > budget
        {
            break;
        }
        listed.push_str(separator);
        listed.push_str(name);
        shown += 1;
    }
    if shown > 0 && shown < name_count {
        listed.push_str(&format!(" and {} more", name_count - shown));
    }
    let detail = format!("{listed}{suffix}");
    let detail = detail.strip_prefix("; ").unwrap_or(&detail).to_owned();
    (title, detail)
}

#[cfg(test)]
fn parse_package_query(
    backend: UpdateBackend,
    code: Option<i32>,
    listing: &str,
    stderr: &[u8],
) -> Result<Vec<Warning>> {
    Ok(package_warnings(
        backend,
        backend.parse_updates(code, listing, std::str::from_utf8(stderr)?)?,
    ))
}

#[cfg(test)]
fn parse_apt_upgrades(listing: &str) -> Vec<Warning> {
    parse_package_query(UpdateBackend::Dpkg, Some(0), listing, b"").unwrap()
}

/// File state snapshot (`inode`, `length`, `modified`); includes `inode` so atomic rename
/// replacements register as changes even if length and mtime match.
#[derive(Debug, PartialEq, Eq)]
struct Written {
    inode: u64,
    length: u64,
    /// `None` for a clock this desktop cannot read, which is stable rather
    /// than absent: an unreadable timestamp must not read as a change every
    /// time it is looked at.
    modified: Option<Duration>,
}

/// Packaging state across watched paths where missing paths stay `None`, ensuring a stable reading
/// on systems without apt.
#[derive(Debug, PartialEq, Eq)]
struct PackagingState(Vec<Option<Written>>);

/// Polls stat instead of watching inodes because apt/dpkg atomically replace these files via
/// rename.
fn packaging_state(paths: &[impl AsRef<Path>]) -> PackagingState {
    PackagingState(
        paths
            .iter()
            .map(|path| {
                let metadata = std::fs::metadata(path).ok()?;
                Some(Written {
                    inode: metadata.ino(),
                    length: metadata.len(),
                    modified: metadata
                        .modified()
                        .ok()
                        .and_then(|written| written.duration_since(UNIX_EPOCH).ok()),
                })
            })
            .collect(),
    )
}

/// Schedules expensive subprocess scans (such as apt) at the earlier of the slow mirror heartbeat
/// or local watched-file change settle.
struct ScanSchedule {
    due: Instant,
    /// When it was last asked, or `None` before the first time.  This is what
    /// `settle` is measured from.
    scanned: Option<Instant>,
    heartbeat: Duration,
    settle: Duration,
}

impl ScanSchedule {
    /// Starts due, so the first pass is the whole list rather than the cheap
    /// half of it.
    fn new(now: Instant, heartbeat: Duration, settle: Duration) -> Self {
        Self {
            due: now,
            scanned: None,
            heartbeat,
            settle,
        }
    }

    /// Whether this pass asks, recording that it did.  After a scan only the
    /// heartbeat is outstanding; a change arriving later brings it forward
    /// again.
    fn take(&mut self, now: Instant) -> bool {
        if now < self.due {
            return false;
        }
        self.scanned = Some(now);
        self.due = now + self.heartbeat;
        true
    }

    /// Defers `due` to `scanned + settle` rather than scanning immediately, coalescing bursty
    /// upgrades to one scan per settle interval while still scanning the final write.
    fn note_change(&mut self, now: Instant) {
        let earliest = self
            .scanned
            .map_or(now, |scanned| (scanned + self.settle).max(now));
        self.due = self.due.min(earliest);
    }
}

/// Session-home directory for app warning files; documents outlive the writing process so apps
/// remain authoritative when not running.
const APPLICATION_WARNING_DIRECTORY: &str = ".local/state/seeddesk/warnings";
const APPLICATION_WARNING_BY_REPOSITORY: &str = "by-repository";
/// Beside the apps' own folders, the folder holding one folder per sandboxed
/// repository app (`<repository>/<id>`) that its dismissals are mirrored into.
const APPLICATION_DISMISSALS_BY_REPOSITORY: &str = "dismissed-by-repository";
const APPLICATION_SOURCE: &str = "application";
/// The one document shape this desktop reads.  A later shape states a later
/// number, so an app written for one is never read as though it were the
/// other.
const APPLICATION_DOCUMENT_SCHEMA: u32 = 1;
/// What one application may leave.  These are bounds on a file the desktop
/// reads every pass, and on the share of one list any single app can take.
const MAX_APPLICATION_DOCUMENT_BYTES: u64 = 64 * 1024;
const MAX_APPLICATION_WARNINGS: usize = 32;

/// Catalog-published app allowlist (`id -> Option<repo>`, `None` for flat
/// `<id>.json`/`host_access`). Unlisted files are never opened, dropping removed apps' rows and
/// blocking arbitrary home-directory writes.
static PUBLISHED_APPLICATIONS: Mutex<BTreeMap<String, Option<String>>> =
    Mutex::new(BTreeMap::new());

/// Distinguishes 'catalog not yet initialized' (source waits) from a valid empty catalog ('warns
/// for none').
static APPLICATIONS_SETTLED: AtomicBool = AtomicBool::new(false);

pub fn note_applications_settled() {
    if !APPLICATIONS_SETTLED.swap(true, Ordering::AcqRel) {
        wake_collector();
    }
}

/// Updates the allowed warning applications and each sandboxed repository app's folder whenever the
/// catalog changes (including an empty catalog).
pub fn publish_applications(applications: impl IntoIterator<Item = (String, Option<String>)>) {
    let published = applications
        .into_iter()
        .filter(|(application, repository)| {
            safe_application_identifier(application)
                && repository.as_deref().is_none_or(safe_repository_name)
        })
        .collect();
    let mut current = PUBLISHED_APPLICATIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let changed = *current != published;
    *current = published;
    drop(current);
    if changed {
        wake_collector();
    }
}

/// The `(application_id, repository)` pairs of currently published sandboxed
/// repository applications, in application-id order, for the lock-card readers.
pub fn published_repository_applications() -> Vec<(String, String)> {
    PUBLISHED_APPLICATIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .filter_map(|(application, repository)| {
            repository
                .as_ref()
                .map(|repository| (application.clone(), repository.clone()))
        })
        .collect()
}

/// Whether one identifier can name only a document inside the store.  The
/// catalog has already validated every identifier it carries; this is repeated
/// here because this is the code that turns one into a path.
fn safe_application_identifier(application: &str) -> bool {
    !application.is_empty()
        && application.len() <= 64
        && !application.bytes().all(|byte| byte == b'.')
        && application.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
}

/// Whether one repository name matches the catalog's path-safe rule: a safe
/// identifier whose first byte is an ASCII letter or digit.
fn safe_repository_name(repository: &str) -> bool {
    safe_application_identifier(repository)
        && repository
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplicationDocument {
    schema: u32,
    warnings: Vec<DocumentWarning>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentWarning {
    key: String,
    title: String,
    #[serde(default)]
    detail: String,
    /// Unix-epoch seconds when this row becomes visible (absent/0 means immediately), letting an
    /// app schedule future warnings while running for when it won't be.
    #[serde(default)]
    show_after: i64,
    #[serde(default)]
    press: DocumentPress,
    #[serde(default)]
    section: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum DocumentPress {
    #[default]
    Open,
    /// Delete the row, the way its close mark does. The application learns of
    /// it from its dismissal document like any other deletion.
    Dismiss,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Published {
    show_after: i64,
    warning: Warning,
}

enum Reading {
    /// There is no document.  An application with nothing to warn about is the
    /// ordinary case, and it is also how an app clears its last row.
    Absent,
    /// Raw, unbounded rows replacing the app's prior rows; bounded later by
    /// Warning::for_application once paired with the app ID.
    Rows(Vec<DocumentWarning>),
    /// There is a document and it cannot be used, described in the bounded,
    /// content-free terms a diagnostic may carry.
    Unusable(String),
}

/// Aggregates all repository apps into one Provider (shared refresh, bound, and list slot) while
/// isolating per-app state so one rewrite affects only that app.
#[derive(Default)]
struct Applications {
    resolves_absence: bool,
    /// The published application-to-repository map of the last pass, so a
    /// repository ownership change drops cached rows and error state rather
    /// than keeping an earlier owner's rows under a broken new document.
    published: BTreeMap<String, Option<String>>,
    /// The last usable document each application left.  A document caught
    /// half-written keeps the rows it is replacing instead of blinking them
    /// off the list for the moment it takes to land.
    documents: BTreeMap<String, Vec<Published>>,
    /// What was last said about each application's document, so a document
    /// nobody fixes is reported when it breaks and not once per second for as
    /// long as it stays broken.
    reported: BTreeMap<String, String>,
}

impl Provider for Applications {
    fn id(&self) -> &'static str {
        APPLICATION_SOURCE
    }

    fn resolves_absence(&self) -> bool {
        self.resolves_absence
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        // Session home (from handshake) and catalog (from next request) aren't known at generation
        // start; return None so the list isn't cleared prematurely.
        let (Some(home), true) = (session_home(), APPLICATIONS_SETTLED.load(Ordering::Acquire))
        else {
            return Ok(None);
        };
        let published = PUBLISHED_APPLICATIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        self.follow(&published);
        Ok(Some(self.collect(
            &home.join(APPLICATION_WARNING_DIRECTORY),
            &published,
            unix_seconds(),
        )))
    }
}

impl Applications {
    fn follow(&mut self, published: &BTreeMap<String, Option<String>>) {
        let unchanged = |application: &String| {
            published
                .get(application)
                .is_some_and(|repository| self.published.get(application) == Some(repository))
        };
        self.documents
            .retain(|application, _| unchanged(application));
        self.reported
            .retain(|application, _| unchanged(application));
        self.published.clone_from(published);
    }

    fn collect(
        &mut self,
        directory: &Path,
        published: &BTreeMap<String, Option<String>>,
        now: i64,
    ) -> Vec<Warning> {
        self.resolves_absence = true;
        let mut found = Vec::new();
        for (application, repository) in published {
            let reading = match repository.as_deref() {
                Some(repository) => read_repository_document(directory, repository, application),
                None => read_application_document(&directory.join(format!("{application}.json"))),
            };
            match reading {
                Reading::Absent => {
                    self.documents.remove(application);
                    self.report(application, None);
                }
                Reading::Rows(rows) => {
                    // Drops invalid/nameless individual rows rather than rejecting the whole
                    // document so the app's other valid concerns still appear.
                    let rows = rows
                        .into_iter()
                        .filter_map(|row| {
                            Warning::for_application(
                                application,
                                repository.as_deref(),
                                &row.key,
                                &row.title,
                                &row.detail,
                                row.press,
                                row.section.as_deref(),
                            )
                            .map(|warning| Published {
                                show_after: row.show_after,
                                warning,
                            })
                        })
                        .collect();
                    self.documents.insert(application.clone(), rows);
                    self.report(application, None);
                }
                Reading::Unusable(condition) => {
                    self.resolves_absence = false;
                    self.report(application, Some(condition));
                }
            }
            let Some(rows) = self.documents.get(application) else {
                continue;
            };
            found.extend(
                rows.iter()
                    .filter(|row| row.show_after <= now)
                    .map(|row| row.warning.clone()),
            );
        }
        found
    }

    fn report(&mut self, application: &str, condition: Option<String>) {
        match condition {
            Some(condition) => {
                if self.reported.get(application) != Some(&condition) {
                    eprintln!(
                        "application_warnings_unusable application={application} {condition}"
                    );
                    self.reported.insert(application.to_owned(), condition);
                }
            }
            None => {
                self.reported.remove(application);
            }
        }
    }
}

fn parse_application_document(bytes: &[u8]) -> Reading {
    let document: ApplicationDocument = match serde_json::from_slice(bytes) {
        Ok(document) => document,
        Err(error) => {
            return Reading::Unusable(format!(
                "condition=malformed line={} column={}",
                error.line(),
                error.column()
            ))
        }
    };
    if document.schema != APPLICATION_DOCUMENT_SCHEMA {
        return Reading::Unusable(format!(
            "condition=schema stated={} expected={APPLICATION_DOCUMENT_SCHEMA}",
            document.schema
        ));
    }
    if document.warnings.len() > MAX_APPLICATION_WARNINGS {
        return Reading::Unusable(format!(
            "condition=too-many stated={} limit={MAX_APPLICATION_WARNINGS}",
            document.warnings.len()
        ));
    }
    Reading::Rows(document.warnings)
}

/// Reads by-repository/<repository>/<application>/<application>.json, rejecting symlinks on any
/// directory component and symlinks or special files at the document.
fn read_repository_document(directory: &Path, repository: &str, application: &str) -> Reading {
    if !safe_repository_name(repository) || !safe_application_identifier(application) {
        return Reading::Absent;
    }
    let by_repository = directory.join(APPLICATION_WARNING_BY_REPOSITORY);
    match std::fs::symlink_metadata(&by_repository) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {}
        Ok(_) => return Reading::Unusable("condition=invalid-by-repository-directory".to_owned()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Reading::Absent,
        Err(error) => {
            return Reading::Unusable(format!("condition=unreadable error={:?}", error.kind()))
        }
    }
    let repo_dir = by_repository.join(repository);
    match std::fs::symlink_metadata(&repo_dir) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {}
        Ok(_) => return Reading::Unusable("condition=invalid-repository-directory".to_owned()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Reading::Absent,
        Err(error) => {
            return Reading::Unusable(format!("condition=unreadable error={:?}", error.kind()))
        }
    }
    let app_dir = repo_dir.join(application);
    match std::fs::symlink_metadata(&app_dir) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {}
        Ok(_) => return Reading::Unusable("condition=invalid-app-directory".to_owned()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Reading::Absent,
        Err(error) => {
            return Reading::Unusable(format!("condition=unreadable error={:?}", error.kind()))
        }
    }
    let path = app_dir.join(format!("{application}.json"));
    match read_bounded_no_follow(&path) {
        Ok(Some(bytes)) => parse_application_document(&bytes),
        Ok(None) => Reading::Absent,
        Err(condition) => Reading::Unusable(condition),
    }
}

/// Rejects any malformed or oversized (>32 rows) document as a whole rather than silently repairing
/// or truncating, so misbehaving apps do not appear to work.
fn read_application_document(path: &Path) -> Reading {
    let bytes = match read_bounded(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Reading::Absent,
        Err(condition) => return Reading::Unusable(condition),
    };
    parse_application_document(&bytes)
}

fn read_bounded_no_follow(path: &Path) -> std::result::Result<Option<Vec<u8>>, String> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err("condition=symlink".to_owned());
        }
        Err(error) => return Err(format!("condition=unreadable error={:?}", error.kind())),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("condition=unreadable error={:?}", error.kind()))?;
    if !metadata.is_file() {
        return Err("condition=not-regular-file".to_owned());
    }
    let mut bytes = Vec::new();
    file.take(MAX_APPLICATION_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("condition=unreadable error={:?}", error.kind()))?;
    if bytes.len() as u64 > MAX_APPLICATION_DOCUMENT_BYTES {
        return Err(format!(
            "condition=oversized limit={MAX_APPLICATION_DOCUMENT_BYTES}"
        ));
    }
    Ok(Some(bytes))
}

fn read_bounded(path: &Path) -> std::result::Result<Option<Vec<u8>>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("condition=unreadable error={:?}", error.kind())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_APPLICATION_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("condition=unreadable error={:?}", error.kind()))?;
    if bytes.len() as u64 > MAX_APPLICATION_DOCUMENT_BYTES {
        return Err(format!(
            "condition=oversized limit={MAX_APPLICATION_DOCUMENT_BYTES}"
        ));
    }
    Ok(Some(bytes))
}

/// Session-home directory where each app's dismissal file (named by catalog ID) is written so apps
/// learn when a user deletes a row.
const APPLICATION_DISMISSAL_DIRECTORY: &str = ".local/state/seeddesk/warnings/dismissed";
const DISMISSAL_DOCUMENT_SCHEMA: u32 = 1;
const DISMISSAL_RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Bounds directory entries scanned when pruning stale dismissal files; guards against external
/// clutter since the desktop writes at most one per app.
const MAX_DISMISSAL_DIRECTORY_ENTRIES: usize = 1024;

/// For each application, the keys of the rows the person deleted that the
/// application is still stating.
pub type Dismissals = BTreeMap<String, BTreeSet<String>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DismissalUpdate {
    pub known: Dismissals,
    /// For each application in `known` whose rows came from a sandboxed
    /// repository app folder, the repository those rows were read from.
    pub repositories: BTreeMap<String, String>,
    pub complete: bool,
}

#[derive(Debug, Serialize)]
struct DismissalDocument<'a> {
    schema: u32,
    dismissed: &'a BTreeSet<String>,
}

/// What the generation last said was dismissed, and the count of times that
/// changed, which is what lets the writer tell a change it has not written
/// from a wait that merely ran out.
#[derive(Default)]
struct DismissalBoard {
    stated: Option<DismissalUpdate>,
    revision: u64,
}

static DISMISSALS: Mutex<DismissalBoard> = Mutex::new(DismissalBoard {
    stated: None,
    revision: 0,
});
static DISMISSALS_CHANGED: Condvar = Condvar::new();

/// Replaces active dismissals via a background worker (never blocking the caller, which owes the
/// compositor a frame); unchanged state wakes nothing.
pub fn publish_dismissals(dismissals: DismissalUpdate) {
    let mut board = DISMISSALS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if board.stated.as_ref() == Some(&dismissals) {
        return;
    }
    board.stated = Some(dismissals);
    board.revision = board.revision.wrapping_add(1);
    DISMISSALS_CHANGED.notify_all();
}

/// Atomically writes active dismissal files via rename and prunes all others (including leftovers
/// from prior desktop runs); skips creating an empty directory.
#[cfg(test)]
fn write_dismissals(directory: &Path, dismissals: &Dismissals) -> std::io::Result<()> {
    write_dismissal_update(
        directory,
        &DismissalUpdate {
            known: dismissals.clone(),
            repositories: BTreeMap::new(),
            complete: true,
        },
    )
}

fn write_dismissal_update(directory: &Path, update: &DismissalUpdate) -> std::io::Result<()> {
    let dismissals = &update.known;
    let stated: Dismissals = dismissals
        .iter()
        .filter(|(application, keys)| safe_application_identifier(application) && !keys.is_empty())
        .map(|(application, keys)| (application.clone(), keys.clone()))
        .collect();
    if !stated.is_empty() {
        std::fs::create_dir_all(directory)?;
    }
    for (application, keys) in &stated {
        let document = serde_json::to_vec(&DismissalDocument {
            schema: DISMISSAL_DOCUMENT_SCHEMA,
            dismissed: keys,
        })
        .map_err(std::io::Error::other)?;
        let destination = directory.join(format!("{application}.json"));
        let unchanged = std::fs::read(&destination).is_ok_and(|current| current == document);
        if unchanged {
            continue;
        }
        // The staged file's leading dot keeps it from ever being read as an
        // application's document: no catalog ID this desktop accepts is made
        // of dots alone.
        seeddesk_atomic_file::write(&destination, &document)?;
    }
    mirror_repository_dismissals(directory, update);
    if !update.complete {
        return Ok(());
    }
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries.take(MAX_DISMISSAL_DIRECTORY_ENTRIES) {
        let entry = entry?;
        let name = entry.file_name();
        let standing = name
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .is_some_and(|application| stated.contains_key(application));
        if !standing {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// Mirrors dismissals into SeedDesk-created dismissed-by-repository/<repo>/<app> dirs (bind-mounted
/// RO into sandboxes); never creates dirs or follows symlinks.
fn mirror_repository_dismissals(directory: &Path, update: &DismissalUpdate) {
    let Some(warnings_root) = directory.parent() else {
        return;
    };
    let by_repository_root = warnings_root.join(APPLICATION_DISMISSALS_BY_REPOSITORY);
    let Ok(by_repository_meta) = std::fs::symlink_metadata(&by_repository_root) else {
        return;
    };
    if by_repository_meta.file_type().is_symlink() || !by_repository_meta.is_dir() {
        return;
    }
    let Ok(repo_entries) = std::fs::read_dir(&by_repository_root) else {
        return;
    };
    let mut seen = 0_usize;
    for repo_entry in repo_entries {
        if seen >= MAX_DISMISSAL_DIRECTORY_ENTRIES {
            break;
        }
        seen += 1;
        let Ok(repo_entry) = repo_entry else {
            continue;
        };
        let repo_name = repo_entry.file_name();
        let Some(repository) = repo_name
            .to_str()
            .filter(|repository| safe_repository_name(repository))
        else {
            continue;
        };
        let repo_dismissed = by_repository_root.join(repository);
        let Ok(repo_meta) = std::fs::symlink_metadata(&repo_dismissed) else {
            continue;
        };
        if repo_meta.file_type().is_symlink() || !repo_meta.is_dir() {
            continue;
        }
        let Ok(app_entries) = std::fs::read_dir(&repo_dismissed) else {
            continue;
        };
        for app_entry in app_entries {
            if seen >= MAX_DISMISSAL_DIRECTORY_ENTRIES {
                break;
            }
            seen += 1;
            let Ok(app_entry) = app_entry else {
                continue;
            };
            let name = app_entry.file_name();
            let Some(application) = name
                .to_str()
                .filter(|application| safe_application_identifier(application))
            else {
                continue;
            };
            let app_dismissed = repo_dismissed.join(application);
            let Ok(app_meta) = std::fs::symlink_metadata(&app_dismissed) else {
                continue;
            };
            if app_meta.file_type().is_symlink() || !app_meta.is_dir() {
                continue;
            }
            let destination = app_dismissed.join(format!("{application}.json"));
            let keys = update
                .repositories
                .get(application)
                .filter(|named| named.as_str() == repository)
                .and_then(|_| update.known.get(application))
                .filter(|keys| !keys.is_empty());
            if let Some(keys) = keys {
                let Ok(document) = serde_json::to_vec(&DismissalDocument {
                    schema: DISMISSAL_DOCUMENT_SCHEMA,
                    dismissed: keys,
                }) else {
                    continue;
                };
                let unchanged = read_bounded_no_follow(&destination)
                    .ok()
                    .flatten()
                    .is_some_and(|current| current == document);
                if unchanged {
                    continue;
                }
                if let Ok(mut stage) = seeddesk_atomic_file::Replacing::create_exact(&destination) {
                    if std::io::Write::write_all(&mut stage, &document).is_ok() {
                        let _ = stage.commit();
                    }
                }
            } else if update.complete {
                match std::fs::remove_file(&destination) {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(_) => {}
                }
            }
        }
    }
}

/// Keeps dismissal files synced for the generation; the first pass on learning session home also
/// cleans up leftover files from prior desktop runs.
fn run_dismissals() {
    let mut written: Option<u64> = None;
    let mut reported = false;
    loop {
        let (dismissals, revision) = {
            let mut board = DISMISSALS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while board.stated.is_none() || written == Some(board.revision) {
                board = DISMISSALS_CHANGED
                    .wait(board)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            (
                board
                    .stated
                    .clone()
                    .expect("the shell published a snapshot"),
                board.revision,
            )
        };
        let outcome = match session_home() {
            Some(home) => {
                write_dismissal_update(&home.join(APPLICATION_DISMISSAL_DIRECTORY), &dismissals)
            }
            None => Err(std::io::Error::from(ErrorKind::NotFound)),
        };
        match outcome {
            Ok(()) => {
                written = Some(revision);
                reported = false;
            }
            Err(error) => {
                // Said once per run of failures: the retry below would
                // otherwise say it every second for as long as it lasts.
                if !reported && session_home().is_some() {
                    eprintln!("warning_dismissals_unwritable error={:?}", error.kind());
                    reported = true;
                }
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt nothing announces a directory becoming writable
                // or the session home becoming known, so the writer tries again
                let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(DISMISSAL_RETRY_INTERVAL));
            }
        }
    }
}

/// The wall clock in the units a document states its own timing in.  A clock
/// this desktop cannot read at all reads as the epoch, which shows every row
/// rather than hiding one somebody is waiting for.
fn unix_seconds() -> i64 {
    seeddesk_core::clock::wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Updates snapshots for succeeded providers while retaining failed ones; returns None until all
/// ready sources answer or when unchanged so partial/unchanged scans never drop warnings or churn
/// the shell.
fn refresh_sources(
    snapshots: &mut BTreeMap<String, WarningSnapshot>,
    providers: &mut [&mut dyn Provider],
) -> Option<WarningSnapshot> {
    let mut changed = false;
    let mut waiting = false;
    for provider in providers.iter_mut() {
        match provider.scan() {
            Ok(Some(warnings)) => {
                let warnings = WarningSnapshot::answered(
                    normalized(warnings, provider.id()),
                    provider.resolves_absence().then_some(provider.id()),
                );
                if snapshots.get(provider.id()) != Some(&warnings) {
                    snapshots.insert(provider.id().to_owned(), warnings);
                    changed = true;
                }
            }
            Ok(None) => waiting |= provider.blocks_publication(),
            Err(error) => {
                eprintln!(
                    "warning_source_unavailable source={} error={error:#}",
                    provider.id()
                );
            }
        }
    }
    (changed && !waiting && !snapshots.is_empty()).then(|| {
        let mut rows: Vec<_> = snapshots
            .values()
            .flat_map(|snapshot| snapshot.iter())
            .cloned()
            .collect();
        combine_project_updates(&mut rows);
        let present = rows.iter().map(Warning::identity).collect();
        rows.truncate(MAX_WARNINGS);
        let answered = snapshots
            .values()
            .flat_map(|snapshot| snapshot.answered.iter().cloned())
            .collect();
        WarningSnapshot {
            rows,
            answered,
            present,
        }
    })
}

/// Keeps only well-formed warnings belonging to the provider that returned
/// them, with one row per stable key.
fn normalized(warnings: Vec<Warning>, source: &str) -> Vec<Warning> {
    let mut keys = BTreeSet::new();
    warnings
        .into_iter()
        .filter(|warning| warning.source == source && keys.insert(warning.key.clone()))
        .take(MAX_WARNINGS)
        .collect()
}

struct Host {
    /// `None` until the first complete pass.  In particular, starting the
    /// worker is not itself evidence that the machine has no warnings.
    warnings: Arc<Mutex<Option<Arc<WarningSnapshot>>>>,
    started: AtomicBool,
    wake: Option<Arc<seeddesk_wait::Wake>>,
}

static HOST: OnceLock<Host> = OnceLock::new();

pub fn wake_collector() {
    if let Some(wake) = HOST.get().and_then(|host| host.wake.as_ref()) {
        let _ = wake.wake();
    }
}

/// Starts the collector once for this generation process.  Its first scan is
/// immediate and every command it runs is on this worker, never on a request
/// that owes the compositor a frame.
pub fn start() {
    let host = HOST.get_or_init(|| Host {
        warnings: Arc::new(Mutex::new(None)),
        started: AtomicBool::new(false),
        wake: seeddesk_wait::Wake::new().ok().map(Arc::new),
    });
    if host.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let warnings = Arc::clone(&host.warnings);
    match std::thread::Builder::new()
        .name("seeddesk-warnings".to_owned())
        .spawn(move || run(&warnings))
    {
        Ok(_) => eprintln!("warning_collector_started"),
        Err(error) => eprintln!("warning_collector_unstartable error={error:#}"),
    }
    if let Err(error) = std::thread::Builder::new()
        .name("seeddesk-warning-dismissals".to_owned())
        .spawn(run_dismissals)
    {
        eprintln!("warning_dismissals_unstartable error={error:#}");
    }
}

fn run(shared: &Mutex<Option<Arc<WarningSnapshot>>>) {
    use std::os::fd::AsFd;
    let backend = selected_update_backend();
    let mut updates = PackageUpdates::new(backend);
    let watched_paths = backend.map_or(&[][..], |backend| backend.update_scan().watched_paths);
    let mut applications = Applications::default();
    let mut dependencies = Dependencies;
    let mut official = official_updates::OfficialUpdates;
    let mut host_kernel = HostKernelSettings;
    let mut privileged_service = PrivilegedService;
    let mut spawner = Spawner;
    let mut test_clock = TestClock;
    // A change to root's test clock is an input too, so its notice comes
    // and goes at once.
    let test_clock_moves = seeddesk_core::clock::held::moves();
    let mut root_work = root_work::RootWork::new();
    // Read the prior account exit even when this new session is legacy. This
    // selects only its notice, never the session's controller or endpoints.
    let mut account_recovery = AccountRecovery {
        layout: seeddesk_core::locations::RuntimeLocations::for_uid(unsafe { libc::geteuid() })
            .ok(),
    };
    let mut host_power = HostPowerAccess;
    let mut rust = rust_toolchain::RustToolchain;
    let mut servers = server_updates::ServerUpdates;
    let mut snapshots = BTreeMap::new();
    let mut schedule = ScanSchedule::new(
        seeddesk_core::clock::behaviour(),
        PACKAGE_REFRESH_INTERVAL,
        PACKAGE_SETTLE_INTERVAL,
    );
    let mut packaging = packaging_state(watched_paths);
    let wake = HOST.get().and_then(|host| host.wake.as_ref());
    let mut paths: Option<seeddesk_wait::Paths> = None;
    let mut watch_failed = false;
    loop {
        if let Some(wake) = wake {
            let _ = wake.clear();
        }
        if let Some(moves) = &test_clock_moves {
            let _ = moves.clear();
        }
        // Subscribe before reading so changes during the scan are not missed.
        let followed = follow_warning_paths(&mut paths, || warning_paths(watched_paths));
        if let Err(error) = &followed {
            if !watch_failed {
                eprintln!("warning_inputs_not_followed error={error}");
            }
            paths = None;
        }
        watch_failed = followed.is_err();
        // A supervisor can die without rewriting its record. Retain its pidfd
        // across the scan and wait, so that departure is an input too.
        let supervisor = seeddesk_core::spawner::health_process();
        let now = seeddesk_core::clock::behaviour();
        // Snapshot packaging state before scanning so changes landing during slow scans trigger the
        // next pass.
        let current = packaging_state(watched_paths);
        if current != packaging {
            packaging = current;
            schedule.note_change(now);
        }
        // Notices and effective host settings are read every pass, away from
        // rendering. Repairing a setting clears its warning on the next scan.
        update_checks::begin_scan();
        let mut due: Vec<&mut dyn Provider> = vec![
            &mut applications,
            &mut dependencies,
            &mut official,
            &mut rust,
            &mut host_kernel,
            &mut privileged_service,
            &mut spawner,
            &mut test_clock,
            &mut root_work,
            &mut account_recovery,
            &mut host_power,
            &mut servers,
        ];
        let scan_due = schedule.take(now);
        if scan_due {
            updates.request();
        }
        if scan_due || updates.background() {
            due.push(&mut updates);
        }
        if let Some(warnings) = refresh_sources(&mut snapshots, &mut due) {
            *shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(warnings));
            PUBLISHED.get().copied().unwrap_or(|| {})();
        }
        drop(due);
        let now = seeddesk_core::clock::behaviour();
        let wall = unix_seconds();
        let periodic = [
            root_work.next_wait(now),
            update_checks::next_wait(wall.max(0) as u64),
        ]
        .into_iter()
        .flatten()
        .min();
        let timeout = collector_wait(
            now,
            &schedule,
            periodic,
            &applications,
            wall,
            !watch_failed && wake.is_some() && supervisor.is_ok(),
        );
        let mut inputs = Vec::new();
        if let Some(paths) = &paths {
            inputs.push((paths.as_fd(), seeddesk_wait::Interest::Readable));
        }
        if let Some(wake) = wake {
            inputs.push((wake.as_fd(), seeddesk_wait::Interest::Readable));
        }
        if let Some(moves) = &test_clock_moves {
            inputs.push((moves.as_fd(), seeddesk_wait::Interest::Readable));
        }
        if let Ok(Some(process)) = &supervisor {
            inputs.push((process.as_fd(), seeddesk_wait::Interest::Readable));
        }
        let _ = seeddesk_wait::first_ready(&inputs, &seeddesk_wait::Once::after(timeout));
    }
}

fn follow_warning_paths(
    paths: &mut Option<seeddesk_wait::Paths>,
    mut inputs: impl FnMut() -> Vec<PathBuf>,
) -> std::io::Result<()> {
    if paths.is_none() {
        *paths = Some(seeddesk_wait::Paths::new(inputs())?);
    }
    let paths = paths.as_mut().expect("subscribed warning inputs");
    // Drain events before rediscovering descendants so creations during discovery/scan stay queued.
    paths.take()?;
    paths.replace(inputs())?;
    Ok(())
}

fn host_kernel_warning_paths(root: &Path) -> Vec<PathBuf> {
    let devices = root.join("sys/block");
    let mut paths = vec![devices.clone(), root.join("sys/fs/cgroup/io.cost.qos")];
    if let Ok(entries) = std::fs::read_dir(devices) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("nvme") {
                // A device directory may arrive before its address and queue.
                // Follow their parent before the census decides it is absent.
                paths.push(entry.path().join("dev"));
                paths.push(entry.path().join("mq"));
            }
        }
    }
    paths
}

fn warning_paths(packages: &[&str]) -> Vec<PathBuf> {
    use seeddesk_core::locations;
    let mut paths = packages
        .iter()
        .map(|path| PathBuf::from(*path))
        .collect::<Vec<_>>();
    paths.extend(
        [
            locations::SPAWNER_MARKER_PATH,
            locations::SPAWNER_RUNNING_PATH,
            locations::SPAWNER_DISPLAY_MANAGER_ADOPTION_PATH,
            locations::BACKGROUND_START_NOTICE_PATH,
            locations::PRIVILEGED_SERVICE_SOCKET_PATH,
        ]
        .map(PathBuf::from),
    );
    paths.extend(host_kernel_warning_paths(Path::new("/")));
    paths.extend(
        HOST_POWER_FILES
            .iter()
            .map(|path| Path::new("/").join(path)),
    );
    if let Some(home) = session_home() {
        paths.push(home.join(".local/state/seeddesk"));
        paths.push(home.join(APPLICATION_WARNING_DIRECTORY));
        paths.push(seeddesk_ui::network_activity::path_for_home(home));
    }
    // SAFETY: geteuid only reads this generation's account identity.
    if let Ok(layout) = locations::RuntimeLocations::for_uid(unsafe { libc::geteuid() }) {
        paths.push(
            layout
                .resolve(locations::STATE_DIRECTORY)
                .join(locations::ACCOUNT_RECOVERY_NOTICE_NAME),
        );
    }
    #[cfg(feature = "fault-injection")]
    if let Some(path) = std::env::var_os("SEEDDESK_TEST_PRIVILEGED_SERVICE_READY") {
        paths.push(path.into());
    }
    #[cfg(feature = "fault-injection")]
    if let Some(root) = std::env::var_os("SEEDDESK_TEST_HOST_POWER_ROOT") {
        paths.extend(
            HOST_POWER_FILES
                .iter()
                .map(|path| Path::new(&root).join(path)),
        );
    }
    #[cfg(feature = "fault-injection")]
    if let Some(root) = std::env::var_os("SEEDDESK_TEST_HOST_KERNEL_ROOT") {
        paths.extend(host_kernel_warning_paths(Path::new(&root)));
    }
    paths
}

fn collector_wait(
    now: Instant,
    schedule: &ScanSchedule,
    root: Option<Duration>,
    applications: &Applications,
    wall: i64,
    followed: bool,
) -> Duration {
    let warning = applications
        .documents
        .values()
        .flatten()
        .filter_map(|row| {
            (row.show_after > wall).then_some(Duration::from_secs(
                row.show_after.saturating_sub(wall) as u64,
            ))
        })
        .min();
    [
        Some(schedule.due.saturating_duration_since(now)),
        root,
        warning,
        (!followed).then_some(Duration::from_secs(1)),
    ]
    .into_iter()
    .flatten()
    .min()
    .expect("the package scan has a deadline")
}

pub fn snapshot() -> Option<Arc<WarningSnapshot>> {
    let host = HOST.get()?;
    host.warnings
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .cloned()
}

#[cfg(any(test, feature = "test-support"))]
pub fn for_test(key: &str, title: &str, detail: &str) -> Warning {
    Warning::new("test", key, title, detail).expect("a test warning has a title and identity")
}

#[cfg(any(test, feature = "test-support"))]
pub fn apt_for_test(key: &str, title: &str, detail: &str) -> Warning {
    Warning::new(UpdateBackend::Dpkg.update_source(), key, title, detail)
        .expect("a test package upgrade has a title and identity")
}

#[cfg(any(test, feature = "test-support"))]
pub fn server_for_test(alias: &str, backend: UpdateBackend) -> Warning {
    let mut warning = Warning::new(
        server_updates::SOURCE,
        &format!("upgrades:{alias}:0123456789abcdef"),
        &format!("1 package update is ready to install on {alias}"),
        "openssl",
    )
    .expect("a test server upgrade has a title and identity");
    warning.server_upgrade = Some(ServerUpgrade {
        alias: alias.to_owned(),
        backend,
    });
    warning
}

#[cfg(any(test, feature = "test-support"))]
pub fn pacman_for_test(key: &str) -> Warning {
    Warning::new(
        "pacman",
        key,
        "Package update available",
        "Saved package lists",
    )
    .unwrap()
}

#[cfg(any(test, feature = "test-support"))]
pub fn rust_toolchain_for_test(release: &str, pinned: &str) -> Warning {
    rust_toolchain::for_test(release, pinned)
}

#[cfg(any(test, feature = "test-support"))]
pub fn dependency_for_test(key: &str) -> Warning {
    Warning::new(
        DEPENDENCY_SOURCE,
        key,
        "SeedDesk dependency updates available",
        "Open an update chat in Mutator.",
    )
    .unwrap()
}

#[cfg(any(test, feature = "test-support"))]
pub fn official_for_test(commit: &str) -> Warning {
    Warning::new(
        official_updates::SOURCE,
        &format!("official:{commit}"),
        "Official SeedDesk updates available",
        "Review and integrate official changes in Mutator.",
    )
    .unwrap()
}

#[cfg(any(test, feature = "test-support"))]
pub fn official_fast_forward_for_test(commit: &str, checkout: &std::path::Path) -> Warning {
    let mut warning = official_for_test(commit);
    warning.official_press = OfficialPress::Terminal(checkout.to_owned());
    warning
}

#[cfg(any(test, feature = "test-support"))]
pub fn application_for_test(application: &str, key: &str, title: &str, detail: &str) -> Warning {
    Warning::for_application(
        application,
        None,
        key,
        title,
        detail,
        DocumentPress::Open,
        None,
    )
    .expect("a test warning has a title and identity")
}

#[cfg(any(test, feature = "test-support"))]
pub fn repository_application_for_test(
    application: &str,
    repository: &str,
    key: &str,
    title: &str,
    detail: &str,
) -> Warning {
    Warning::for_application(
        application,
        Some(repository),
        key,
        title,
        detail,
        DocumentPress::Open,
        None,
    )
    .expect("a test warning has a title and identity")
}

#[cfg(any(test, feature = "test-support"))]
pub fn sectioned_for_test(
    application: &str,
    key: &str,
    title: &str,
    detail: &str,
    section: &str,
) -> Warning {
    Warning::for_application(
        application,
        None,
        key,
        title,
        detail,
        DocumentPress::Open,
        Some(section),
    )
    .expect("a test warning has a title and identity")
}

#[cfg(any(test, feature = "test-support"))]
pub fn dismissible_for_test(application: &str, key: &str, title: &str, detail: &str) -> Warning {
    Warning::for_application(
        application,
        None,
        key,
        title,
        detail,
        DocumentPress::Dismiss,
        None,
    )
    .expect("a test warning has a title and identity")
}

// Session identity is supplied only by the runtime's accepted handshake.
static SESSION_HOME: OnceLock<PathBuf> = OnceLock::new();
static PUBLISHED: OnceLock<fn()> = OnceLock::new();
pub fn adopt_session_home(home: &Path) {
    let _ = SESSION_HOME.set(home.to_owned());
}
fn session_home() -> Option<&'static Path> {
    SESSION_HOME.get().map(PathBuf::as_path)
}
/// Install the runtime's notification edge before starting the collector.
pub fn on_publication(published: fn()) {
    let _ = PUBLISHED.set(published);
}

#[cfg(feature = "test-support")]
pub fn package_update_command_for_test() -> &'static str {
    TEST_UPDATE_BACKEND
        .get()
        .map_or("", UpdateBackend::update_command)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn warning_watches_follow_device_attributes_after_partial_discovery() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let device = root.join("sys/block/nvme0n1");
        std::fs::create_dir_all(device.parent().unwrap()).unwrap();
        let mut paths = None;
        let mut first = true;
        follow_warning_paths(&mut paths, || {
            let found = host_kernel_warning_paths(root);
            if std::mem::take(&mut first) {
                // Creation after discovery, before the initial subscription.
                std::fs::create_dir(&device).unwrap();
            }
            found
        })
        .unwrap();
        assert!(seeddesk_core::resource_control::host_io_cost_warning_at(root).is_none());
        std::fs::create_dir_all(device.join("mq/0")).unwrap();
        assert!(seeddesk_wait::ready(
            paths.as_ref().unwrap(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now,
        )
        .unwrap());
        follow_warning_paths(&mut paths, || host_kernel_warning_paths(root)).unwrap();
        assert!(seeddesk_core::resource_control::host_io_cost_warning_at(root).is_none());
        seeddesk_atomic_file::write(device.join("dev"), b"259:0\n").unwrap();
        assert!(seeddesk_wait::ready(
            paths.as_ref().unwrap(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now,
        )
        .unwrap());
        follow_warning_paths(&mut paths, || host_kernel_warning_paths(root)).unwrap();
        assert!(seeddesk_core::resource_control::host_io_cost_warning_at(root).is_some());
    }

    #[test]
    fn collector_waits_for_a_source_or_the_next_scheduled_warning() {
        let now = seeddesk_core::clock::behaviour();
        let mut schedule =
            ScanSchedule::new(now, PACKAGE_REFRESH_INTERVAL, PACKAGE_SETTLE_INTERVAL);
        assert!(schedule.take(now));
        let mut applications = Applications::default();
        assert_eq!(
            collector_wait(now, &schedule, None, &applications, 100, true),
            PACKAGE_REFRESH_INTERVAL
        );
        applications.documents.insert(
            "fixture".into(),
            vec![Published {
                show_after: 110,
                warning: Warning::new("fixture", "due", "Due", "A scheduled concern").unwrap(),
            }],
        );
        assert_eq!(
            collector_wait(now, &schedule, None, &applications, 100, true),
            Duration::from_secs(10)
        );
        assert_eq!(
            collector_wait(now, &schedule, None, &applications, 110, true),
            PACKAGE_REFRESH_INTERVAL,
            "a displayed warning is no overdue timer"
        );
        assert_eq!(
            collector_wait(now, &schedule, None, &applications, 100, false),
            Duration::from_secs(1),
            "retry only while notifications are unavailable"
        );
    }
    #[test]
    fn a_stopped_account_recovery_is_visible_in_the_next_session_and_can_be_dismissed() {
        let notice = br#"{"schema":1,"id":"0123456789abcdef0123456789abcdef","reason":"SeedDesk stopped after repeated failures. Repair the installed build before starting it again."}"#;
        let warnings = account_recovery_warning(notice).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].detail.contains("Repair the installed build"));
        assert!(warnings[0].dismiss_on_press);
        assert!(account_recovery_warning(br#"{"schema":1,"id":"bad","reason":"broken"}"#).is_err());
        assert_eq!(
            warnings[0].title,
            "SeedDesk stopped after repeated desktop failures"
        );
        let login = br#"{"schema":1,"id":"0123456789abcdef0123456789abcdef","title":"SeedDesk could not start at your last login","reason":"The host part no longer prepares logins for this build."}"#;
        let warnings = account_recovery_warning(login).unwrap();
        assert_eq!(
            warnings[0].title,
            "SeedDesk could not start at your last login"
        );
        assert!(warnings[0].dismiss_on_press);
        assert!(account_recovery_warning(
            br#"{"schema":1,"id":"0123456789abcdef0123456789abcdef","title":7,"reason":"broken"}"#
        )
        .is_err());
    }
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_power_notice_reads_its_own_package_and_ignores_backlight_ownership() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        // SAFETY: geteuid reads the test's desktop identity.
        let uid = unsafe { libc::geteuid() };
        assert!(!host_power_ready_at(root, uid, uid));
        for path in HOST_POWER_FILES {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let bytes = if path.ends_with(".json") {
                format!("{{\"version\":1,\"user\":\"fixture\",\"uid\":{uid}}}")
            } else {
                String::new()
            };
            seeddesk_atomic_file::write(&target, bytes.as_bytes()).unwrap();
            std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert!(host_power_ready_at(root, uid, uid));
        // A backlight the account does not own needs no setup: logind sets
        // brightness for the login.
        let brightness = root.join("sys/class/backlight/fixture/brightness");
        std::fs::create_dir_all(brightness.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&brightness, b"23\n").unwrap();
        std::fs::set_permissions(&brightness, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(host_power_ready_at(root, uid, uid));
        std::fs::remove_file(root.join(HOST_POWER_FILES[3])).unwrap();
        assert!(!host_power_ready_at(root, uid, uid));
        assert_eq!(std::fs::read(&brightness).unwrap(), b"23\n");
    }

    #[test]
    fn a_test_clock_root_switched_on_is_a_notice_and_one_that_is_off_is_none() {
        use seeddesk_core::clock::held::{Rules, State};
        let on =
            State::On(Rules::parse("hold account_broker.supervision\nhold login.*\n").unwrap());
        let rows = test_clock_warning(&on);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, TEST_CLOCK_SOURCE);
        assert_eq!(
            rows[0].title,
            "Test clock on: SeedDesk will not end a login or desktop that hangs"
        );
        assert_eq!(
            rows[0].detail,
            seeddesk_core::clock::held::switch_off_notice()
        );
        for off in [
            State::NotAllowed,
            State::Absent,
            State::Refused("a link".to_owned()),
            State::On(Rules::parse("").unwrap()),
        ] {
            assert!(test_clock_warning(&off).is_empty(), "{off:?}");
        }
    }

    #[test]
    fn without_maintainer_mode_only_the_asset_repositories_results_show() {
        let seeddesk = br#"{"schema":1,"checked_unix":1,
            "notice":{"key":"0123456789abcdef0123456789abcdef","detail":"3 automatic changes."}}"#;
        assert_eq!(dependency_warnings_for(seeddesk, true).unwrap().0.len(), 1);
        let (rows, checked) = dependency_warnings_for(seeddesk, false).unwrap();
        assert!(rows.is_empty());
        assert_eq!(checked, update_checks::Checked::At(1));
        let assets = br#"{"schema":1,"checked_unix":1,"seeddesk":false,
            "notice":{"key":"0123456789abcdef0123456789abcdef","detail":"1 automatic changes."},
            "security":{"key":"fedcba9876543210fedcba9876543210",
                "title":"Dependencies with known security problems",
                "detail":"smallvec 1.13.2 (our-apps/notes). Builds refuse them."}}"#;
        for maintainer_mode in [false, true] {
            let mut rows = dependency_warnings_for(assets, maintainer_mode).unwrap().0;
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1].title, "Dependencies with known security problems");
            combine_project_updates(&mut rows);
            assert_eq!(rows[0].title, ASSET_UPDATES_TITLE);
            assert_eq!(rows[0].key, "updates:0123456789abcdef0123456789abcdef:-");
        }
    }

    #[test]
    fn fixed_service_notice_names_the_approved_installation_and_clears_on_readiness() {
        let rows = privileged_service_warning(false);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].detail.contains("sudo make run-fast"));
        assert!(!rows[0].detail.contains("answer Y"));
        assert_eq!(rows[0].source, "seeddesk-privileged");
        assert!(privileged_service_warning(true).is_empty());
    }

    #[test]
    fn missing_or_other_account_power_policy_keeps_the_install_notice() {
        let installed = br#"{"version":1,"user":"fixture","uid":1000}"#;
        assert!(power_account_matches(Some(installed), 1000));
        for (bytes, uid) in [
            (None, 1000),
            (Some(installed.as_slice()), 1001),
            (Some(b"partial".as_slice()), 1000),
            (Some(installed.as_slice()), 0),
        ] {
            assert!(!power_account_matches(bytes, uid));
            let rows = host_power_warning(false);
            assert_eq!(rows.len(), 1);
            assert!(rows[0].detail.contains("sudo make run-fast"));
            assert!(!rows[0].detail.contains("answer Y"));
            assert!(rows[0].detail.contains("shut down and restart"));
        }
        assert!(host_power_warning(true).is_empty());
    }

    #[test]
    fn missing_nvme_policy_stays_visible_until_effective_settings_are_repaired() {
        let rows = host_kernel_warning(Some("I/O cost settings missing"));
        assert_eq!(rows.len(), 1);
        assert!(rows[0]
            .title
            .contains("Background jobs can delay disk access"));
        assert!(rows[0]
            .detail
            .contains("sudo systemctl restart seeddesk-host-kernel-settings.service"));
        assert!(rows[0].detail.contains("sudo make run-fast"));
        assert!(rows[0].detail.contains("SeedDesk checkout"));
        assert_eq!(
            host_kernel_warning(Some("another queue missing"))[0].identity(),
            rows[0].identity()
        );
        assert!(host_kernel_warning(None).is_empty());
    }

    #[test]
    fn dependency_notice_is_actionable_and_only_a_complete_empty_report_clears_it() {
        let document = br#"{"schema":1,"checked_unix":1791270233.38,"notice":{"key":"0123456789abcdef0123456789abcdef","detail":"3 automatic changes. Open an update chat in Mutator."}}"#;
        let (rows, checked) = dependency_warnings(document).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(checked, update_checks::Checked::At(1_791_270_233));
        assert!(rows[0].dependency_update_key().is_some());
        assert!(!rows[0].is_package_upgrade());
        let (rows, checked) = dependency_warnings(br#"{"schema":1,"notice":null}"#).unwrap();
        assert!(rows.is_empty());
        assert_eq!(checked, update_checks::Checked::Unstated);
        assert!(
            dependency_warnings(br#"{"schema":1,"notice":{"key":"bad","detail":"x"}}"#).is_err()
        );
        assert!(dependency_warnings(br#"{"schema":2,"notice":null}"#).is_err());
        assert!(dependency_warnings(b"partial").is_err());
        assert!(dependency_warnings(br#"{"schema":1}"#).is_err());
    }

    #[test]
    fn rust_and_dependencies_share_one_offer_without_combining_the_security_notice() {
        let key = "0123456789abcdef0123456789abcdef";
        let document = serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "notice": {"key": key, "detail": "3 automatic changes."},
            "security": {"key": "fedcba9876543210fedcba9876543210", "detail": "A young security fix. Start a chat and say which release."},
        })).unwrap();
        for (dependencies, has_rust) in [(true, true), (true, false), (false, true), (false, false)]
        {
            let mut dependency = Fixed::saying(
                DEPENDENCY_SOURCE,
                if dependencies {
                    dependency_warnings(&document).unwrap().0
                } else {
                    Vec::new()
                },
            );
            let mut rust = Fixed::saying(
                rust_toolchain::SOURCE,
                if has_rust {
                    vec![rust_toolchain::for_test("1.99.0", "1.97.1")]
                } else {
                    Vec::new()
                },
            );
            let mut snapshots = BTreeMap::new();
            let snapshot =
                refresh_sources(&mut snapshots, &mut [&mut dependency, &mut rust]).unwrap();
            let offers: Vec<_> = snapshot
                .iter()
                .filter(|row| row.key.starts_with("updates:"))
                .collect();
            assert_eq!(offers.len(), usize::from(dependencies || has_rust));
            assert_eq!(snapshot.len(), offers.len() + usize::from(dependencies));
            if let Some(offer) = offers.first() {
                assert_eq!(offer.title, "SeedDesk updates available");
                assert!(offer.rust_toolchain_upgrade().is_none());
                let deleted = BTreeSet::from([offer.identity()]);
                assert_eq!(snapshot.reconcile_deletions(&deleted), deleted);
                assert!(snapshot.present.contains(&offer.identity()));
                assert!(offer
                    .dependency_update_key()
                    .unwrap()
                    .starts_with("updates:"));
                assert_eq!(
                    offer.key,
                    format!(
                        "updates:{}:{}",
                        if dependencies { key } else { "-" },
                        if has_rust { "1.99.0" } else { "-" }
                    )
                );
            }
        }
        let make = |release| {
            let mut rows = dependency_warnings(&document).unwrap().0;
            rows.push(rust_toolchain::for_test(release, "1.97.1"));
            combine_project_updates(&mut rows);
            rows.remove(0)
        };
        assert_ne!(make("1.99.0").identity(), make("1.100.0").identity());
        assert_eq!(make("1.99.0").key, format!("updates:{key}:1.99.0"));
    }

    #[test]
    fn the_combined_offer_keeps_both_disabled_checks_dated() {
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join(".local/state/seeddesk");
        std::fs::create_dir_all(&state).unwrap();
        seeddesk_atomic_file::write(
            state.join("dependency-updates.json"),
            br#"{
            "schema":1,"checked_unix":1767268800,
            "notice":{"key":"0123456789abcdef0123456789abcdef","detail":"3 automatic changes."}
        }"#,
        )
        .unwrap();
        seeddesk_atomic_file::write(state.join("rust-toolchain-upgrade.json"), br#"{
            "schema":1,"checked_unix":1767268800,
            "notice":{"key":"1.99.0","title":"Rust 1.99.0 is out; SeedDesk builds with 1.97.1","detail":"Press to update."}
        }"#).unwrap();
        let at = update_checks::Circumstances {
            now: 1_791_263_449,
            choices: Some(seeddesk_ui::network_activity::Preferences::DISABLED),
            facts: Default::default(),
            maintainer_mode: true,
        };
        let mut rows = Dependencies::read(home.path(), &at).unwrap();
        rows.extend(rust_toolchain::RustToolchain::read(home.path(), &at).unwrap());
        combine_project_updates(&mut rows);
        let [row] = rows.as_slice() else {
            panic!("one combined offer")
        };
        assert!(
            row.detail.contains("dependency updates last checked on"),
            "{}",
            row.detail
        );
        assert!(
            row.detail.contains("new Rust releases last checked on"),
            "{}",
            row.detail
        );
        assert_eq!(row.detail.matches("checks are off").count(), 2);
    }

    /// A security fix the age rule holds back is a notice of its own: it
    /// says what to do, and pressing it offers nothing, because a young
    /// release is approved only in a conversation with an agent.
    #[test]
    fn a_security_fix_notice_is_its_own_row_and_offers_no_press() {
        let document = br#"{"schema":1,
            "notice":{"key":"0123456789abcdef0123456789abcdef","detail":"3 automatic changes."},
            "security":{"key":"fedcba9876543210fedcba9876543210","detail":"xwayland 24.1.15 (3 days old). To adopt one, start a chat and say which release."}}"#;
        let (rows, _) = dependency_warnings(document).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].dependency_update_key(), None);
        assert!(rows[1].official_update_key().is_none());
        assert!(rows[1].rust_toolchain_upgrade().is_none());
        assert!(!rows[1].dismiss_on_press && rows[1].application.is_none());
        assert!(rows[1].detail.contains("start a chat"));
        assert_eq!(
            rows[0].dependency_update_key(),
            Some("updates:0123456789abcdef0123456789abcdef:-")
        );
        assert_ne!(rows[0].identity(), rows[1].identity());
        let alone = br#"{"schema":1,"notice":null,
            "security":{"key":"fedcba9876543210fedcba9876543210","detail":"xwayland 24.1.15."}}"#;
        let rows = dependency_warnings(alone).unwrap().0;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].dependency_update_key(), None);
    }

    #[test]
    fn warning_identity_is_stable_compact_and_independent_of_its_words() {
        let warning = Warning::new("test", "warning-0", "First title", "First detail").unwrap();
        let rewritten =
            Warning::new("test", "warning-0", "Different title", "Different detail").unwrap();
        assert_eq!(warning.identity(), rewritten.identity());
        assert_eq!(
            warning.identity().digest(),
            "e94974d1744d406840f31750d05e8859"
        );
        assert!(warning.identity().is_valid());
        let legacy = WarningIdentity(warning.identity().digest().to_owned());
        assert!(legacy.is_valid());
        assert_eq!(legacy, warning.identity());
        let deleted = BTreeSet::from([legacy]);
        let empty = WarningSnapshot::answered(Vec::new(), ["test"]);
        assert_eq!(
            empty.reconcile_deletions(&deleted).len(),
            1,
            "a legacy deletion without source information is retained"
        );
        let learnt = WarningSnapshot::from(vec![warning]).reconcile_deletions(&deleted);
        assert!(learnt.iter().next().unwrap().source().is_some());
        assert!(empty.reconcile_deletions(&learnt).is_empty());
    }

    #[test]
    fn apt_upgrades_become_one_row_counting_them() {
        let listing = "Listing... Done\n\
             libwidget/noble-security 1.8.2 arm64 [upgradable from: 1.8.1]\n\
             firefox/noble-updates 2:141.0+build2-0ubuntu0.24.04.1 amd64 \
             [upgradable from: 2:140.0+build1-0ubuntu0.24.04.1]\n";
        let updates = UpdateBackend::Dpkg
            .parse_updates(Some(0), listing, "")
            .unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].key, "libwidget:arm64");
        assert_eq!(updates[1].package, "firefox");
        assert_eq!(updates[1].installed, "2:140.0+build1-0ubuntu0.24.04.1");
        assert_eq!(updates[1].available, "2:141.0+build2-0ubuntu0.24.04.1");

        let [row] = parse_apt_upgrades(listing).try_into().unwrap();
        assert_eq!(row.title, "2 package updates are ready to install");
        assert_eq!(
            row.detail, "firefox, libwidget",
            "names are listed in order"
        );
        assert!(row.is_package_upgrade());
        assert!(!row.dismiss_on_press);
    }

    #[test]
    fn the_package_row_identity_follows_the_exact_set_of_upgrades() {
        let firefox = "firefox/noble 2.0 amd64 [upgradable from: 1.0]\n";
        let curl = "curl/noble 8.1 amd64 [upgradable from: 8.0]\n";
        let [one] = parse_apt_upgrades(firefox).try_into().unwrap();
        assert_eq!(one.title, "1 package update is ready to install");
        assert_eq!(one.detail, "firefox");
        let [both] = parse_apt_upgrades(&format!("{firefox}{curl}"))
            .try_into()
            .unwrap();
        let [reordered] = parse_apt_upgrades(&format!("{curl}{firefox}"))
            .try_into()
            .unwrap();
        let [newer] = parse_apt_upgrades("firefox/noble 3.0 amd64 [upgradable from: 1.0]\n")
            .try_into()
            .unwrap();
        assert_eq!(both.identity(), reordered.identity());
        assert_ne!(one.identity(), both.identity());
        assert_ne!(one.identity(), newer.identity());
        assert!(parse_apt_upgrades("Listing... Done\n").is_empty());
    }

    #[test]
    fn a_long_package_list_names_what_fits_and_counts_the_rest() {
        let listing = (0..200)
            .map(|index| {
                format!("libreoffice-component-{index:03}/noble 2.0 amd64 [upgradable from: 1.0]\n")
            })
            .collect::<String>();
        let [row] = parse_apt_upgrades(&listing).try_into().unwrap();
        assert_eq!(row.title, "200 package updates are ready to install");
        assert!(row.detail.chars().count() <= MAX_WARNING_DETAIL_CHARS);
        assert!(row
            .detail
            .starts_with("libreoffice-component-000, libreoffice-component-001"));
        let (named, rest) = row.detail.rsplit_once(" and ").unwrap();
        let rest = rest
            .strip_suffix(" more")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert_eq!(named.split(", ").count() + rest, 200, "{}", row.detail);
    }

    #[test]
    fn apt_banners_and_non_upgrade_lines_are_not_warnings() {
        let warnings = parse_apt_upgrades(
            "WARNING: apt does not have a stable CLI interface.\n\
             Listing... Done\n\
             already-current/noble 1.0 amd64 [installed]\n\
             malformed/noble 2.0 amd64 [upgradable from: 1.0\n",
        );
        assert!(warnings.is_empty());
    }

    #[test]
    fn package_update_backend_selects_its_query_paths_and_command() {
        assert_eq!(PackageUpdates::new(None).scan().unwrap(), Some(Vec::new()));
        let root = tempfile::tempdir().unwrap();
        let identity = root.path().join("os-release");
        seeddesk_atomic_file::write(&identity, "ID=unknown-fixture\nVERSION_ID=1\n").unwrap();
        assert!(update_backend_at(root.path()).is_none());
        // Identity is deliberately irrelevant: every registered database is
        // discovered even while this fixture's os-release matches no profile.
        for backend in UpdateBackend::all().iter().copied() {
            let database = backend.database();
            let path = root.path().join(database.path.trim_start_matches('/'));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if database.directory {
                std::fs::create_dir(&path).unwrap();
            } else {
                seeddesk_atomic_file::write(&path, "fixture").unwrap();
            }
            assert_eq!(
                update_backend_at(root.path()),
                None,
                "a database alone is not a scan backend"
            );
            let program = root
                .path()
                .join(backend.update_scan().program.trim_start_matches('/'));
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(&program, "fixture tool").unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(update_backend_at(root.path()), Some(backend));
            if database.directory {
                std::fs::remove_dir(path).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
        for backend in UpdateBackend::all().iter().copied() {
            let database = backend.database();
            let path = root.path().join(database.path.trim_start_matches('/'));
            if database.directory {
                std::fs::create_dir(&path).unwrap();
            } else {
                seeddesk_atomic_file::write(&path, "fixture").unwrap();
            }
        }
        std::fs::remove_file(root.path().join("usr/bin/apt")).unwrap();
        assert_eq!(
            update_backend_at(root.path()),
            Some(UpdateBackend::Pacman),
            "an incidental dpkg database must not hide the available pacman scan"
        );
        use seeddesk_core::host_profiles::Backend;
        for (native, backend, paths, command) in [
            (
                Backend::Dpkg,
                UpdateBackend::Dpkg,
                ["/var/lib/dpkg/status", "/var/lib/apt/lists"],
                "sudo apt update && sudo apt upgrade",
            ),
            (
                Backend::Pacman,
                UpdateBackend::Pacman,
                ["/var/lib/pacman/local", "/var/lib/pacman/sync"],
                "sudo pacman -Syu",
            ),
            (
                Backend::Dnf,
                UpdateBackend::Dnf,
                ["/usr/lib/sysimage/rpm", "/var/cache/libdnf5"],
                "sudo dnf upgrade",
            ),
        ] {
            let _identity = hold_package_backend(native);
            assert_eq!(package_update_command(), command);
            assert_eq!(native, backend);
            assert_eq!(backend.update_scan().watched_paths[..2], paths);
            assert_eq!(backend.update_command(), command);
            assert!(!command.contains('\n'));
        }
        assert_eq!(package_update_command(), "");
        assert_eq!(
            UpdateBackend::Pacman.update_scan().arguments,
            ["-Qu", "--color", "never"]
        );
    }

    #[test]
    fn pacman_upgrades_use_local_index_versions_and_the_package_action() {
        let listing = "firefox 2:141.0-1 -> 2:142.0-1\nlibwidget 1.8-2 -> 1.9-1 [ignored]\n";
        let updates = UpdateBackend::Pacman
            .parse_updates(Some(0), listing, "")
            .unwrap();
        assert_eq!(updates[0].key, "firefox");
        assert_eq!(updates[0].installed, "2:141.0-1");
        assert_eq!(updates[0].available, "2:142.0-1");
        assert!(!updates[0].held && updates[1].held);
        let [row] = parse_package_query(UpdateBackend::Pacman, Some(0), listing, b"")
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(row.title, "2 package updates are ready to install");
        assert_eq!(
            row.detail,
            "firefox, libwidget; 1 held back by package configuration; \
             downloaded system package lists; updates may be missing"
        );
        assert!(row.is_package_upgrade());
        assert!(!row.dismiss_on_press);
        let [apt] = package_warnings(UpdateBackend::Dpkg, updates)
            .try_into()
            .unwrap();
        assert_ne!(
            row.identity(),
            apt.identity(),
            "each backend's row is its own concern"
        );
    }

    #[test]
    fn dnf_upgrades_name_each_architecture_and_the_package_action() {
        let rows = UpdateBackend::Dnf
            .scan_updates_by(|tool, _| {
                Ok(if tool == "/usr/bin/dnf" {
                    (
                        Some(100),
                        "Upgrades\nfirefox.x86_64 142.0-1.fc44 updates\n".to_owned(),
                        String::new(),
                    )
                } else {
                    (
                        Some(0),
                        "firefox.x86_64\t141.0-1.fc44\n".to_owned(),
                        String::new(),
                    )
                })
            })
            .unwrap();
        assert_eq!(rows[0].key, "firefox.x86_64");
        assert_eq!(rows[0].installed, "141.0-1.fc44");
        assert_eq!(rows[0].available, "142.0-1.fc44");
        let [row] = package_warnings(UpdateBackend::Dnf, rows)
            .try_into()
            .unwrap();
        assert_eq!(row.title, "1 package update is ready to install");
        assert_eq!(row.detail, "firefox");
        assert!(row.is_package_upgrade());
        assert!(PackageUpdates::new(Some(UpdateBackend::Dnf)).background());
    }

    #[test]
    fn package_query_errors_never_clear_a_successful_snapshot() {
        for backend in [
            UpdateBackend::Dpkg,
            UpdateBackend::Pacman,
            UpdateBackend::Dnf,
        ] {
            assert!(parse_package_query(backend, Some(0), "", b"")
                .unwrap()
                .is_empty());
            assert!(parse_package_query(backend, Some(2), "", b"failed").is_err());
            assert!(parse_package_query(backend, None, "", b"").is_err());
        }
        assert!(parse_package_query(UpdateBackend::Pacman, Some(1), "", b"")
            .unwrap()
            .is_empty());
        assert!(
            parse_package_query(UpdateBackend::Pacman, Some(1), "", b"database unavailable")
                .is_err()
        );
        assert!(
            parse_package_query(UpdateBackend::Pacman, Some(0), "malformed line", b"").is_err()
        );
    }

    struct Fixed {
        id: &'static str,
        answer: Result<Option<Vec<Warning>>, &'static str>,
    }

    impl Fixed {
        fn saying(id: &'static str, warnings: Vec<Warning>) -> Self {
            Self {
                id,
                answer: Ok(Some(warnings)),
            }
        }

        fn failing(id: &'static str) -> Self {
            Self {
                id,
                answer: Err("offline"),
            }
        }

        fn waiting(id: &'static str) -> Self {
            Self {
                id,
                answer: Ok(None),
            }
        }
    }

    impl Provider for Fixed {
        fn id(&self) -> &'static str {
            self.id
        }

        fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
            self.answer.clone().map_err(|error| anyhow::anyhow!(error))
        }
    }

    fn warning(source: &str, key: &str, title: &str) -> Warning {
        Warning::new(source, key, title, "detail").unwrap()
    }

    #[test]
    fn a_failed_source_retains_its_last_success_without_hiding_other_sources() {
        let mut snapshots = BTreeMap::from([
            (
                "first".to_owned(),
                WarningSnapshot::from(vec![warning("first", "old", "Retained")]),
            ),
            (
                "second".to_owned(),
                WarningSnapshot::from(vec![warning("second", "gone", "Replaced")]),
            ),
        ]);
        let mut failed = Fixed::failing("first");
        let mut fresh = Fixed::saying("second", vec![warning("second", "new", "Fresh")]);
        let warnings = refresh_sources(&mut snapshots, &mut [&mut failed, &mut fresh]).unwrap();
        assert_eq!(
            warnings
                .iter()
                .map(|warning| warning.title.as_str())
                .collect::<Vec<_>>(),
            ["Retained", "Fresh"]
        );
    }

    #[test]
    fn pending_package_downloads_never_hold_other_warning_sources() {
        let (requests, requested) = mpsc::sync_channel(1);
        let (finished, results) = mpsc::channel();
        let mut updates = PackageUpdates {
            backend: Some(UpdateBackend::Pacman),
            requested: false,
            worker: Some(PackageWorker { requests, results }),
            resolves_absence: false,
        };
        let mut snapshots = BTreeMap::new();
        let mut fresh = Fixed::saying("other", vec![warning("other", "first", "First")]);
        let first = refresh_sources(&mut snapshots, &mut [&mut updates, &mut fresh]).unwrap();
        assert_eq!(first.len(), 1);
        assert!(!first.answered.contains(&source_identity("pacman")));
        updates.request();
        assert!(updates.scan().unwrap().is_none());
        requested.try_recv().unwrap();
        finished
            .send(
                UpdateBackend::Pacman
                    .parse_updates(Some(0), "mesa 1-1 -> 2-1\n", "")
                    .map(
                        |updates| seeddesk_core::host_profiles::PackageUpdateSnapshot {
                            updates,
                            resolves_absence: true,
                        },
                    ),
            )
            .unwrap();
        let rows = refresh_sources(&mut snapshots, &mut [&mut updates, &mut fresh]).unwrap();
        assert_eq!(rows.len(), 2);
        let deleted = BTreeSet::from([rows
            .iter()
            .find(|row| row.source == "pacman")
            .unwrap()
            .identity()]);
        fresh.answer = Ok(Some(vec![warning("other", "second", "Second")]));
        updates.request();
        let rows = refresh_sources(&mut snapshots, &mut [&mut updates, &mut fresh]).unwrap();
        assert_eq!(
            rows.len(),
            2,
            "pending scans keep their last package snapshot"
        );
        assert!(rows.iter().any(|row| row.title == "Second"));
        requested.try_recv().unwrap();
        finished
            .send(Err(anyhow::anyhow!("fixture timeout")))
            .unwrap();
        assert!(updates.scan().is_err());
        assert_eq!(snapshots["pacman"].len(), 1);
        finished
            .send(Ok(seeddesk_core::host_profiles::PackageUpdateSnapshot {
                updates: Vec::new(),
                resolves_absence: false,
            }))
            .unwrap();
        let fallback = refresh_sources(&mut snapshots, &mut [&mut updates, &mut fresh]).unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(
            fallback.reconcile_deletions(&deleted),
            deleted,
            "an empty host fallback must preserve the deleted refreshed notice"
        );
        finished
            .send(Ok(seeddesk_core::host_profiles::PackageUpdateSnapshot {
                updates: Vec::new(),
                resolves_absence: true,
            }))
            .unwrap();
        let answered = refresh_sources(&mut snapshots, &mut [&mut updates, &mut fresh]).unwrap();
        assert_eq!(answered.len(), 1);
        assert!(
            answered.reconcile_deletions(&deleted).is_empty(),
            "a complete answer must publish even when its visible rows match the fallback"
        );
        assert!(PackageUpdates::new(Some(UpdateBackend::Dpkg)).background());
    }

    #[test]
    fn a_failed_first_pass_is_not_reported_as_a_successful_empty_snapshot() {
        let mut snapshots = BTreeMap::new();
        let mut failed = Fixed::failing("first");
        assert_eq!(refresh_sources(&mut snapshots, &mut [&mut failed]), None);
        assert!(snapshots.is_empty());
    }

    #[test]
    fn a_pass_that_found_exactly_what_it_already_had_hands_the_shell_nothing() {
        let mut snapshots = BTreeMap::new();
        let mut source = Fixed::saying("first", vec![warning("first", "row", "Standing")]);
        let first = refresh_sources(&mut snapshots, &mut [&mut source])
            .expect("the first pass is what the shell has been waiting for");
        assert_eq!(first.len(), 1);
        assert_eq!(
            refresh_sources(&mut snapshots, &mut [&mut source]),
            None,
            "a source repeating itself must not cost the shell a new list"
        );
        source.answer = Ok(Some(Vec::new()));
        assert_eq!(
            refresh_sources(&mut snapshots, &mut [&mut source]),
            Some(WarningSnapshot::answered(Vec::new(), ["first"])),
            "the source resolving its last concern is news"
        );
    }

    /// Guards generation handoff: if one source answers before another is initialized, returning
    /// half the list would falsely clear warnings.
    #[test]
    fn a_source_that_cannot_answer_yet_holds_the_whole_list_back() {
        let mut snapshots = BTreeMap::new();
        let mut ready = Fixed::saying("first", vec![warning("first", "row", "Standing")]);
        let mut waiting = Fixed::waiting("second");
        assert_eq!(
            refresh_sources(&mut snapshots, &mut [&mut ready, &mut waiting]),
            None,
            "no list at all is published until every source has answered once"
        );
        assert_eq!(
            snapshots.get("first").map(|snapshot| snapshot.len()),
            Some(1),
            "the source that did answer is still remembered for the pass that publishes"
        );
        waiting.answer = Ok(Some(vec![warning("second", "row", "Also standing")]));
        assert_eq!(
            titles(&refresh_sources(&mut snapshots, &mut [&mut ready, &mut waiting]).unwrap()),
            ["Standing", "Also standing"]
        );
    }

    struct Store {
        directory: tempfile::TempDir,
    }

    impl Store {
        fn new() -> Self {
            Self {
                directory: tempfile::tempdir().expect("a directory to keep test documents in"),
            }
        }

        fn path(&self) -> &Path {
            self.directory.path()
        }

        fn write(&self, application: &str, document: &str) {
            seeddesk_atomic_file::write(self.path().join(format!("{application}.json")), document)
                .expect("a test document is writable");
        }

        fn clear(&self, application: &str) {
            std::fs::remove_file(self.path().join(format!("{application}.json")))
                .expect("a test document is removable");
        }
    }

    fn published(applications: &[&str]) -> BTreeMap<String, Option<String>> {
        applications
            .iter()
            .map(|application| ((*application).to_owned(), None))
            .collect()
    }

    fn published_pairs(applications: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        applications
            .iter()
            .map(|(application, repository)| {
                ((*application).to_owned(), repository.map(str::to_owned))
            })
            .collect()
    }

    fn titles(warnings: &[Warning]) -> Vec<&str> {
        warnings
            .iter()
            .map(|warning| warning.title.as_str())
            .collect()
    }

    #[test]
    fn an_application_puts_up_a_warning_and_takes_it_down_by_writing_its_document() {
        let store = Store::new();
        let mut applications = Applications::default();
        store.write(
            "notepad",
            r#"{"schema": 1, "warnings": [
                {"key": "unsaved", "title": "Notice me!", "detail": "Two drafts are unsaved"}
            ]}"#,
        );
        let raised = applications.collect(store.path(), &published(&["notepad"]), 1_000);
        assert_eq!(titles(&raised), ["Notice me!"]);
        assert_eq!(raised[0].detail, "Two drafts are unsaved");
        assert_eq!(raised[0].application.as_deref(), Some("notepad"));

        store.write("notepad", r#"{"schema": 1, "warnings": []}"#);
        assert!(
            applications
                .collect(store.path(), &published(&["notepad"]), 1_000)
                .is_empty(),
            "an application writing itself without the row is how it clears the row"
        );

        store.write(
            "notepad",
            r#"{"schema": 1, "warnings": [{"key": "unsaved", "title": "Notice me!"}]}"#,
        );
        assert_eq!(
            titles(&applications.collect(store.path(), &published(&["notepad"]), 1_000)),
            ["Notice me!"]
        );
        store.clear("notepad");
        assert!(
            applications
                .collect(store.path(), &published(&["notepad"]), 1_000)
                .is_empty(),
            "removing the document clears the rows it was holding up"
        );
    }

    #[test]
    fn a_row_is_held_until_the_moment_the_application_stated_for_it() {
        let store = Store::new();
        let mut applications = Applications::default();
        store.write(
            "notepad",
            r#"{"schema": 1, "warnings": [
                {"key": "now", "title": "Standing"},
                {"key": "later", "title": "Due", "show_after": 2000}
            ]}"#,
        );
        assert_eq!(
            titles(&applications.collect(store.path(), &published(&["notepad"]), 1_999)),
            ["Standing"],
            "a row stated for later is not on the list, and is not counted on the badge"
        );
        assert_eq!(
            titles(&applications.collect(store.path(), &published(&["notepad"]), 2_000)),
            ["Standing", "Due"],
            "the moment it named is the moment it stands, with nothing else written"
        );
    }

    #[test]
    fn a_row_may_ask_for_a_press_to_delete_it_instead_of_opening_its_application() {
        let store = Store::new();
        let mut applications = Applications::default();
        store.write(
            "notepad",
            r#"{"schema": 1, "warnings": [
                {"key": "seen", "title": "Look at me", "press": "dismiss"},
                {"key": "stated", "title": "Open me", "press": "open"},
                {"key": "silent", "title": "Open me as well"}
            ]}"#,
        );
        let raised = applications.collect(store.path(), &published(&["notepad"]), 1_000);
        assert_eq!(
            raised
                .iter()
                .map(|warning| warning.dismiss_on_press)
                .collect::<Vec<_>>(),
            [true, false, false],
            "only the row that asked for it is deleted by a press"
        );
        assert_eq!(raised[0].application_key(), Some(("notepad", "seen")));

        store.write(
            "notepad",
            r#"{"schema": 1, "warnings": [
                {"key": "seen", "title": "Look at me", "press": "launch-missiles"}
            ]}"#,
        );
        assert_eq!(
            titles(&applications.collect(store.path(), &published(&["notepad"]), 1_000)),
            ["Look at me", "Open me", "Open me as well"],
            "a press this desktop does not know refuses the document whole, \
             and the rows it was replacing go on standing"
        );
    }

    #[test]
    fn a_row_may_name_the_section_of_its_application_a_press_opens() {
        let store = Store::new();
        let mut applications = Applications::default();
        store.write(
            "settings",
            r#"{"schema": 1, "warnings": [
                {"key": "offline", "title": "Not on any network", "section": "network"},
                {"key": "plain", "title": "Open me"},
                {"key": "odd", "title": "Open me too", "section": "Net work"}
            ]}"#,
        );
        let raised = applications.collect(store.path(), &published(&["settings"]), 1_000);
        assert_eq!(
            raised
                .iter()
                .map(|warning| warning.section.as_deref())
                .collect::<Vec<_>>(),
            [Some("network"), None, None],
            "a section no application could declare opens the application plainly"
        );
    }

    #[test]
    fn only_a_row_an_application_raised_has_an_application_key() {
        assert_eq!(
            warning("apt", "notepad/seen", "Upgrade").application_key(),
            None
        );
        let raised = application_for_test("notepad", "unsaved drafts", "Notice me!", "");
        assert_eq!(
            raised.application_key(),
            Some(("notepad", "unsaved drafts")),
            "the key comes back as the application stated it, without the \
             prefix that keeps it apart from another application's"
        );
    }

    fn dismissals(stated: &[(&str, &[&str])]) -> Dismissals {
        stated
            .iter()
            .map(|(application, keys)| {
                (
                    (*application).to_owned(),
                    keys.iter().map(|key| (*key).to_owned()).collect(),
                )
            })
            .collect()
    }

    fn documents_in(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn a_deletion_is_stated_to_its_application_and_taken_back_when_it_is_forgotten() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("dismissed");

        write_dismissals(&directory, &Dismissals::new()).unwrap();
        assert!(
            !directory.exists(),
            "a desktop with nothing to report leaves no directory behind"
        );

        write_dismissals(
            &directory,
            &dismissals(&[("notepad", &["unsaved", "stale"]), ("paint", &["canvas"])]),
        )
        .unwrap();
        assert_eq!(documents_in(&directory), ["notepad.json", "paint.json"]);
        assert_eq!(
            std::fs::read_to_string(directory.join("notepad.json")).unwrap(),
            r#"{"schema":1,"dismissed":["stale","unsaved"]}"#
        );

        write_dismissals(&directory, &dismissals(&[("paint", &["canvas"])])).unwrap();
        assert_eq!(
            documents_in(&directory),
            ["paint.json"],
            "an application whose deletions were all forgotten has no document"
        );

        write_dismissals(&directory, &Dismissals::new()).unwrap();
        assert!(documents_in(&directory).is_empty());
    }

    #[test]
    fn a_previous_desktop_process_leaves_no_deletion_standing_that_this_one_forgot() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("dismissed");
        std::fs::create_dir_all(&directory).unwrap();
        seeddesk_atomic_file::write(
            directory.join("notepad.json"),
            r#"{"schema":1,"dismissed":["unsaved"]}"#,
        )
        .unwrap();
        seeddesk_atomic_file::write(directory.join(".notepad.json.new"), "{").unwrap();

        write_dismissals(&directory, &dismissals(&[("paint", &["canvas"])])).unwrap();
        assert_eq!(
            documents_in(&directory),
            ["paint.json"],
            "what another process left, whole or half-written, is taken away"
        );
    }

    #[test]
    fn a_dismissal_names_only_a_document_inside_its_directory() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("dismissed");
        write_dismissals(
            &directory,
            &dismissals(&[("../escape", &["key"]), ("notepad", &[])]),
        )
        .unwrap();
        assert!(
            !directory.exists() && !home.path().join("escape.json").exists(),
            "an identifier that is no catalog ID, and an application with \
             nothing deleted, write nothing anywhere"
        );
    }

    #[test]
    fn an_incomplete_first_application_scan_preserves_restored_deletions() {
        for condition in 0..4 {
            let store = Store::new();
            let valid = r#"{"schema":1,"warnings":[{"key":"unsaved","title":"Standing"}]}"#;
            store.write("notepad", valid);
            let mut original = Applications::default();
            let rows = original.collect(store.path(), &published(&["notepad"]), 0);
            let deleted = rows.iter().map(Warning::identity).collect::<BTreeSet<_>>();
            match condition {
                0 => store.write("notepad", "{"),
                1 => store.write(
                    "notepad",
                    &"x".repeat(MAX_APPLICATION_DOCUMENT_BYTES as usize + 1),
                ),
                2 => store.write("notepad", r#"{"schema":2,"warnings":[]}"#),
                _ => {
                    store.clear("notepad");
                    std::fs::create_dir(store.path().join("notepad.json")).unwrap();
                }
            }
            let mut restored = Applications::default();
            let rows = restored.collect(store.path(), &published(&["notepad"]), 1);
            assert!(!restored.resolves_absence());
            let snapshot = WarningSnapshot::answered(rows, std::iter::empty::<&str>());
            assert_eq!(snapshot.reconcile_deletions(&deleted), deleted);
            if condition == 3 {
                std::fs::remove_dir(store.path().join("notepad.json")).unwrap();
            }
            store.write("notepad", valid);
            let rows = restored.collect(store.path(), &published(&["notepad"]), 2);
            assert!(restored.resolves_absence());
            let snapshot = WarningSnapshot::answered(rows, [APPLICATION_SOURCE]);
            assert_eq!(snapshot.reconcile_deletions(&deleted), deleted);
            assert!(snapshot
                .iter()
                .all(|warning| deleted.contains(&warning.identity())));
            store.clear("notepad");
            let rows = restored.collect(store.path(), &published(&["notepad"]), 3);
            assert!(WarningSnapshot::answered(rows, [APPLICATION_SOURCE])
                .reconcile_deletions(&deleted)
                .is_empty());
        }
    }

    #[test]
    fn dismissal_publication_waits_for_authority_before_removing_old_documents() {
        assert!(DismissalBoard::default().stated.is_none());
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("dismissed");
        write_dismissals(&directory, &dismissals(&[("notepad", &["unsaved"])])).unwrap();
        let incomplete = DismissalUpdate {
            known: Dismissals::new(),
            repositories: BTreeMap::new(),
            complete: false,
        };
        write_dismissal_update(&directory, &incomplete).unwrap();
        assert_eq!(documents_in(&directory), ["notepad.json"]);
        let known = DismissalUpdate {
            known: dismissals(&[("paint", &["canvas"])]),
            repositories: BTreeMap::new(),
            complete: false,
        };
        write_dismissal_update(&directory, &known).unwrap();
        assert_eq!(documents_in(&directory), ["notepad.json", "paint.json"]);
        let complete = DismissalUpdate {
            complete: true,
            ..incomplete.clone()
        };
        assert_ne!(incomplete, complete);
        write_dismissal_update(&directory, &complete).unwrap();
        assert!(documents_in(&directory).is_empty());
    }

    #[test]
    fn a_document_caught_half_written_keeps_the_rows_it_is_replacing() {
        let store = Store::new();
        let mut applications = Applications::default();
        store.write(
            "notepad",
            r#"{"schema": 1, "warnings": [{"key": "unsaved", "title": "Standing"}]}"#,
        );
        assert_eq!(
            titles(&applications.collect(store.path(), &published(&["notepad"]), 0)),
            ["Standing"]
        );
        for half_written in [
            r#"{"schema": 1, "warnings": [{"key": "unsav"#,
            r#"{"schema": 2, "warnings": []}"#,
            r#"{"schema": 1, "warnings": [], "future": true}"#,
        ] {
            store.write("notepad", half_written);
            assert_eq!(
                titles(&applications.collect(store.path(), &published(&["notepad"]), 0)),
                ["Standing"],
                "an unusable document must not blink its application's rows off the list"
            );
        }
        store.write(
            "notepad",
            r#"{"schema": 1, "warnings": [{"key": "unsaved", "title": "Replaced"}]}"#,
        );
        assert_eq!(
            titles(&applications.collect(store.path(), &published(&["notepad"]), 0)),
            ["Replaced"]
        );
    }

    #[test]
    fn a_document_larger_than_the_desktop_will_hold_is_refused_whole() {
        let store = Store::new();
        let mut applications = Applications::default();
        let padding = "x".repeat(MAX_APPLICATION_DOCUMENT_BYTES as usize);
        store.write(
            "notepad",
            &format!(r#"{{"schema": 1, "warnings": [{{"key": "k", "title": "{padding}"}}]}}"#),
        );
        assert!(applications
            .collect(store.path(), &published(&["notepad"]), 0)
            .is_empty());
        let rows = (0..=MAX_APPLICATION_WARNINGS)
            .map(|index| format!(r#"{{"key": "{index}", "title": "Row {index}"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        store.write(
            "notepad",
            &format!(r#"{{"schema": 1, "warnings": [{rows}]}}"#),
        );
        assert!(
            applications
                .collect(store.path(), &published(&["notepad"]), 0)
                .is_empty(),
            "one application may not take the whole list, and is told so rather than trimmed"
        );
    }

    #[test]
    fn only_a_published_application_can_put_a_row_on_the_list() {
        let store = Store::new();
        let mut applications = Applications::default();
        store.write(
            "notepad",
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Kept"}]}"#,
        );
        store.write(
            "not-an-app",
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Ignored"}]}"#,
        );
        assert_eq!(
            titles(&applications.collect(store.path(), &published(&["notepad"]), 0)),
            ["Kept"]
        );
        assert!(
            applications
                .collect(store.path(), &published(&[]), 0)
                .is_empty(),
            "an app that has left the catalog takes its rows with it"
        );
    }

    #[test]
    fn two_applications_warning_about_the_same_thing_are_two_rows() {
        let store = Store::new();
        let mut applications = Applications::default();
        for application in ["notepad", "paint"] {
            store.write(
                application,
                r#"{"schema": 1, "warnings": [
                    {"key": "unsaved", "title": "Unsaved work"},
                    {"key": "unsaved", "title": "Repeated"}
                ]}"#,
            );
        }
        let warnings = normalized(
            applications.collect(store.path(), &published(&["notepad", "paint"]), 0),
            APPLICATION_SOURCE,
        );
        assert_eq!(
            titles(&warnings),
            ["Unsaved work", "Unsaved work"],
            "one key means one row within an application, and never across two"
        );
        assert_eq!(
            warnings
                .iter()
                .filter_map(|warning| warning.application.as_deref())
                .collect::<Vec<_>>(),
            ["notepad", "paint"]
        );
    }

    #[test]
    fn an_identifier_that_could_name_anything_but_a_document_is_refused() {
        for identifier in ["notepad", "task-manager", "app.2", "a_b"] {
            assert!(
                safe_application_identifier(identifier),
                "{identifier:?} is an ordinary catalog identifier"
            );
        }
        for identifier in [
            "",
            "..",
            ".",
            "../../etc/passwd",
            "note/pad",
            "Notepad",
            "n\0",
        ] {
            assert!(
                !safe_application_identifier(identifier),
                "{identifier:?} must never be turned into a path"
            );
        }
    }

    fn watched(directory: &Path) -> [std::path::PathBuf; 2] {
        [directory.join("status"), directory.join("lists")]
    }

    /// Sets one path's modification time.  A test states the timestamps it is
    /// reasoning about rather than letting two writes race the kernel's coarse
    /// clock, which can hand both of them the same one.
    pub fn set_modified(path: &Path, seconds: i64) {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())
            .expect("a test path holds no NUL byte");
        let moment = libc::timespec {
            tv_sec: seconds as libc::time_t,
            tv_nsec: 0,
        };
        // SAFETY: the path is NUL-terminated and live for the call, and the
        // array is the two timespecs `utimensat` reads through the pointer.
        let set =
            unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), [moment, moment].as_ptr(), 0) };
        assert_eq!(set, 0, "a test owns the files whose times it sets");
    }

    #[test]
    fn a_machine_nobody_is_changing_reads_the_same_every_pass() {
        let store = Store::new();
        let paths = watched(store.path());
        let bare = packaging_state(&paths);
        assert_eq!(
            bare,
            packaging_state(&paths),
            "a machine that carries none of these files must not look like it is changing"
        );
        seeddesk_atomic_file::write(&paths[0], "Package: firefox\n")
            .expect("a test file is writable");
        std::fs::create_dir(&paths[1]).expect("a test directory is creatable");
        let installed = packaging_state(&paths);
        assert_ne!(bare, installed);
        assert_eq!(
            installed,
            packaging_state(&paths),
            "having read a state once is not itself a change to it"
        );
    }

    /// What an `apt upgrade`, an `apt-get install`, or a bare `dpkg -i` leaves
    /// behind, on any VT and in any terminal: dpkg writes its new status file
    /// beside the old one and renames it over the top.
    #[test]
    fn a_status_file_replaced_in_place_is_a_change() {
        let store = Store::new();
        let paths = watched(store.path());
        seeddesk_atomic_file::write(&paths[0], "Version: 1\n").expect("a test file is writable");
        set_modified(&paths[0], 1_000);
        let before = packaging_state(&paths);
        let fresh = store.path().join("status-new");
        seeddesk_atomic_file::write(&fresh, "Version: 2\n").expect("a test file is writable");
        std::fs::rename(&fresh, &paths[0]).expect("a test file is replaceable");
        set_modified(&paths[0], 1_000);
        assert_ne!(
            before,
            packaging_state(&paths),
            "a replacement that kept the length and the timestamp is still a replacement"
        );
    }

    /// What an `apt update` leaves behind: the indexes it fetched, renamed
    /// into the list directory from the partial one beside it.
    #[test]
    fn an_index_landing_in_the_list_directory_is_a_change() {
        let store = Store::new();
        let paths = watched(store.path());
        std::fs::create_dir(&paths[1]).expect("a test directory is creatable");
        set_modified(&paths[1], 1_000);
        let before = packaging_state(&paths);
        seeddesk_atomic_file::write(paths[1].join("archive_Packages"), "index")
            .expect("a test file is writable");
        set_modified(&paths[1], 2_000);
        assert_ne!(
            before,
            packaging_state(&paths),
            "the list directory being written is the whole of what an update leaves"
        );
    }

    #[test]
    fn a_change_is_asked_about_at_once_and_a_quiet_machine_only_on_the_heartbeat() {
        let start = seeddesk_core::clock::behaviour();
        let mut schedule =
            ScanSchedule::new(start, PACKAGE_REFRESH_INTERVAL, PACKAGE_SETTLE_INTERVAL);
        assert!(
            schedule.take(start),
            "the first pass asks apt rather than publishing half a list"
        );
        let quiet = start + PACKAGE_SETTLE_INTERVAL * 10;
        assert!(
            !schedule.take(quiet),
            "nothing having happened is not a reason to run a subprocess"
        );
        schedule.note_change(quiet);
        assert!(
            schedule.take(quiet),
            "a change with no recent scan behind it is asked about on the very next pass"
        );
        assert!(!schedule.take(quiet + PACKAGE_REFRESH_INTERVAL - REFRESH_INTERVAL));
        assert!(
            schedule.take(quiet + PACKAGE_REFRESH_INTERVAL),
            "the heartbeat still finds an upgrade that appeared with nobody at the machine"
        );
    }

    /// Models dpkg rewriting state repeatedly then stopping: the final post-upgrade scan must run
    /// promptly rather than waiting for the heartbeat.
    #[test]
    fn a_long_upgrade_costs_one_scan_an_interval_and_one_more_once_it_stops() {
        let start = seeddesk_core::clock::behaviour();
        let mut schedule =
            ScanSchedule::new(start, PACKAGE_REFRESH_INTERVAL, PACKAGE_SETTLE_INTERVAL);
        assert!(schedule.take(start));
        let mut scans = 0;
        let mut pass = start;
        for _ in 0..10 {
            pass += REFRESH_INTERVAL;
            schedule.note_change(pass);
            if schedule.take(pass) {
                scans += 1;
            }
        }
        assert_eq!(
            scans, 3,
            "a hundred packages rewriting the state cost one subprocess per settle interval"
        );
        let last_change = pass;
        loop {
            pass += REFRESH_INTERVAL;
            if schedule.take(pass) {
                break;
            }
            assert!(
                pass < last_change + PACKAGE_REFRESH_INTERVAL,
                "the machine's last word must never be left to the heartbeat to find"
            );
        }
        assert!(
            pass <= last_change + PACKAGE_SETTLE_INTERVAL + REFRESH_INTERVAL,
            "the badge goes as the upgrade ends, not a settle interval and a heartbeat later"
        );
    }

    #[test]
    fn no_installed_update_asks_anyone_to_log_out() {
        // A running login takes an update in place; nothing about one is a
        // row, while failures of the login records still are.
        assert!(spawner_warning(None).is_empty());
        for health in [
            seeddesk_core::spawner::Health::Crashed,
            seeddesk_core::spawner::Health::Unavailable,
        ] {
            assert_eq!(spawner_warning(Some(health)).len(), 1);
        }
        let next = spawner_warning(Some(seeddesk_core::spawner::Health::NextLoginIncompatible));
        assert_eq!(next.len(), 1);
        assert!(next[0].detail.contains("Run make run-fast now"));
        assert!(!next[0].detail.contains("log out and in"));
    }

    #[test]
    fn warning_text_is_single_line_and_bounded_for_every_provider() {
        let warnings = spawner_warning(Some(seeddesk_core::spawner::Health::Unavailable));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].detail.contains("sudo make run-fast"));
        let warnings = spawner_warnings(Some(seeddesk_core::spawner::Health::Unavailable), Some("Background jobs could not start. The desktop login continues. See journalctl -u seeddesk-background-work.service.".into()));
        assert_eq!(
            warnings.len(),
            2,
            "the background notice must not hide a login-record failure"
        );
        assert!(warnings[0].detail.contains("sudo make run-fast"));
        assert!(warnings[1].detail.contains("login continues"));
        assert!(warnings[1]
            .detail
            .contains("seeddesk-background-work.service"));
        assert!(!warnings[1].detail.contains("sudo"));
        let warning = Warning::new("future", "item", "  Needs\nattention  ", &"x".repeat(400))
            .expect("the warning has an identity and title");
        assert_eq!(warning.title, "Needs attention");
        assert_eq!(warning.detail.chars().count(), MAX_WARNING_DETAIL_CHARS);
        assert!(!warning.detail.chars().any(char::is_whitespace));
    }

    #[test]
    fn by_repository_warnings_read_only_their_catalog_source_and_ignore_other_filenames() {
        let store = Store::new();
        let mut applications = Applications::default();

        store.write(
            "shared",
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Flat shared"}]}"#,
        );
        store.write(
            "missing-dir",
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Flat missing-dir"}]}"#,
        );
        store.write(
            "empty-dir",
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Flat empty-dir"}]}"#,
        );
        store.write(
            "flat-app",
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Flat app"}]}"#,
        );

        // Old `by-app/shared/shared.json` is never read.
        let old_dir = store.path().join("by-app/shared");
        std::fs::create_dir_all(&old_dir).unwrap();
        seeddesk_atomic_file::write(
            old_dir.join("shared.json"),
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Old by-app shared"}]}"#,
        )
        .unwrap();

        let repo_a_dir = store.path().join("by-repository/repo-a/shared");
        let repo_b_dir = store.path().join("by-repository/repo-b/shared");
        let empty_dir = store.path().join("by-repository/repo-b/empty-dir");
        let flat_in_repo = store.path().join("by-repository/repo-a/flat-app");
        std::fs::create_dir_all(&repo_a_dir).unwrap();
        std::fs::create_dir_all(&repo_b_dir).unwrap();
        std::fs::create_dir_all(&empty_dir).unwrap();
        std::fs::create_dir_all(&flat_in_repo).unwrap();
        seeddesk_atomic_file::write(
            repo_a_dir.join("shared.json"),
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Repo A shared"}]}"#,
        )
        .unwrap();
        seeddesk_atomic_file::write(
            repo_a_dir.join("other.json"),
            r#"{"schema": 1, "warnings": [{"key": "spoof", "title": "Spoofed other"}]}"#,
        )
        .unwrap();
        seeddesk_atomic_file::write(
            repo_b_dir.join("shared.json"),
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Repo B shared"}]}"#,
        )
        .unwrap();
        seeddesk_atomic_file::write(
            flat_in_repo.join("flat-app.json"),
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Repo A flat-app"}]}"#,
        )
        .unwrap();

        let map_b = published_pairs(&[
            ("shared", Some("repo-b")),
            ("missing-dir", Some("repo-b")),
            ("empty-dir", Some("repo-b")),
            ("other", Some("repo-a")),
            ("flat-app", None),
        ]);
        applications.follow(&map_b);
        let rows = applications.collect(store.path(), &map_b, 1_000);
        assert_eq!(titles(&rows), ["Flat app", "Repo B shared"]);
        assert_eq!(rows[0].repository(), None);
        assert_eq!(rows[1].repository(), Some("repo-b"));

        let map_a = published_pairs(&[("shared", Some("repo-a"))]);
        applications.follow(&map_a);
        let rows = applications.collect(store.path(), &map_a, 1_000);
        assert_eq!(titles(&rows), ["Repo A shared"]);
        assert_eq!(rows[0].repository(), Some("repo-a"));
    }

    #[test]
    fn by_repository_warnings_refuse_symlinks_safely() {
        use std::os::unix::fs::symlink;

        let store = Store::new();
        let outside = tempfile::tempdir().unwrap();
        let outside_dir = outside.path().join("target-dir");
        std::fs::create_dir_all(&outside_dir).unwrap();
        seeddesk_atomic_file::write(
            outside_dir.join("notepad.json"),
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Escaped via dir symlink"}]}"#,
        )
        .unwrap();
        let outside_repo = outside.path().join("target-repo");
        std::fs::create_dir_all(outside_repo.join("repo-escape")).unwrap();
        seeddesk_atomic_file::write(
            outside_repo.join("repo-escape/repo-escape.json"),
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Escaped via repo symlink"}]}"#,
        )
        .unwrap();

        let by_repo = store.path().join("by-repository");
        let repo_a = by_repo.join("repo-a");
        std::fs::create_dir_all(&repo_a).unwrap();

        symlink(&outside_repo, by_repo.join("linked-repo")).unwrap();

        symlink(&outside_dir, repo_a.join("notepad")).unwrap();

        let paint_dir = repo_a.join("paint");
        std::fs::create_dir_all(&paint_dir).unwrap();
        let outside_file = outside.path().join("paint.json");
        seeddesk_atomic_file::write(
            &outside_file,
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Escaped via file symlink"}]}"#,
        )
        .unwrap();
        symlink(&outside_file, paint_dir.join("paint.json")).unwrap();

        let notes_dir = repo_a.join("notes");
        std::fs::create_dir_all(&notes_dir).unwrap();
        seeddesk_atomic_file::write(
            notes_dir.join("notes.json"),
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "Legitimate notes"}]}"#,
        )
        .unwrap();

        let mut applications = Applications::default();
        let map = published_pairs(&[
            ("repo-escape", Some("linked-repo")),
            ("notepad", Some("repo-a")),
            ("notes", Some("repo-a")),
            ("paint", Some("repo-a")),
        ]);
        applications.follow(&map);
        let rows = applications.collect(store.path(), &map, 1_000);
        assert_eq!(titles(&rows), ["Legitimate notes"]);
        assert!(!applications.resolves_absence());
    }

    #[test]
    fn collector_drops_cached_rows_when_an_applications_repository_changes() {
        let store = Store::new();
        let repo_a_dir = store.path().join("by-repository/repo-a/shared");
        let repo_b_dir = store.path().join("by-repository/repo-b/shared");
        std::fs::create_dir_all(&repo_a_dir).unwrap();
        std::fs::create_dir_all(&repo_b_dir).unwrap();
        seeddesk_atomic_file::write(
            repo_a_dir.join("shared.json"),
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "From repo A"}]}"#,
        )
        .unwrap();
        seeddesk_atomic_file::write(repo_b_dir.join("shared.json"), "{broken").unwrap();
        store.write(
            "shared",
            r#"{"schema": 1, "warnings": [{"key": "k", "title": "From flat file"}]}"#,
        );

        let mut applications = Applications::default();
        let from_a = published_pairs(&[("shared", Some("repo-a"))]);
        applications.follow(&from_a);
        assert_eq!(
            titles(&applications.collect(store.path(), &from_a, 1_000)),
            ["From repo A"]
        );

        // Switching from repo-a to repo-b whose document is malformed must drop
        // repo-a's cached rows instead of keeping them under repo-b.
        let from_b = published_pairs(&[("shared", Some("repo-b"))]);
        applications.follow(&from_b);
        assert!(applications
            .collect(store.path(), &from_b, 1_000)
            .is_empty());

        // Switching from a flat file (no repository) to repo-b whose document
        // is malformed must also drop the flat file's cached rows.
        let from_flat = published_pairs(&[("shared", None)]);
        applications.follow(&from_flat);
        assert_eq!(
            titles(&applications.collect(store.path(), &from_flat, 1_000)),
            ["From flat file"]
        );
        applications.follow(&from_b);
        assert!(applications
            .collect(store.path(), &from_b, 1_000)
            .is_empty());
    }

    #[test]
    fn repository_warning_identities_include_their_repository_while_flat_identities_stay_unchanged()
    {
        let flat = application_for_test("focus-timer", "unfinished", "Title", "Detail");
        let repo_a = repository_application_for_test(
            "focus-timer",
            "repo-a",
            "unfinished",
            "Title",
            "Detail",
        );
        let repo_b = repository_application_for_test(
            "focus-timer",
            "repo-b",
            "unfinished",
            "Title",
            "Detail",
        );

        assert_eq!(
            flat.identity().as_str(),
            "41efee511d2a7ce989c60ea238ca93ae.cfc766d9e15263c8"
        );
        assert_ne!(repo_a.identity(), repo_b.identity());
        assert_ne!(repo_a.identity(), flat.identity());
        assert_ne!(repo_b.identity(), flat.identity());
        assert!(repo_a.identity().is_valid());
        assert!(repo_b.identity().is_valid());
    }

    #[test]
    fn dismissal_updates_mirror_into_existing_repository_dismissal_folders_and_prune_when_cleared()
    {
        use std::os::unix::fs::symlink;

        let warnings_root = tempfile::tempdir().unwrap();
        let legacy_dismissed = warnings_root.path().join("dismissed");
        let by_repo = warnings_root.path().join("dismissed-by-repository");
        let repo_a_x = by_repo.join("repo-a/shared");
        let repo_b_x = by_repo.join("repo-b/shared");
        std::fs::create_dir_all(&repo_a_x).unwrap();
        std::fs::create_dir_all(&repo_b_x).unwrap();
        // The apps' own writable folders are never written into.
        let apps_own = warnings_root.path().join("by-repository/repo-a/shared");
        std::fs::create_dir_all(&apps_own).unwrap();

        let outside_repo = tempfile::tempdir().unwrap();
        let outside_app = tempfile::tempdir().unwrap();
        symlink(outside_repo.path(), by_repo.join("rogue-repo")).unwrap();
        symlink(outside_app.path(), by_repo.join("repo-a/rogue-app")).unwrap();

        let update_a = DismissalUpdate {
            known: dismissals(&[
                ("shared", &["unsaved"]),
                ("uncreated", &["item"]),
                ("rogue-app", &["escape"]),
            ]),
            repositories: BTreeMap::from([
                ("shared".to_owned(), "repo-a".to_owned()),
                ("uncreated".to_owned(), "repo-a".to_owned()),
                ("rogue-app".to_owned(), "repo-a".to_owned()),
            ]),
            complete: true,
        };
        write_dismissal_update(&legacy_dismissed, &update_a).unwrap();

        assert_eq!(
            std::fs::read_to_string(repo_a_x.join("shared.json")).unwrap(),
            r#"{"schema":1,"dismissed":["unsaved"]}"#
        );
        assert!(
            !repo_b_x.join("shared.json").exists(),
            "dismissals for repo-a must not be mirrored into repo-b"
        );
        assert!(
            !by_repo.join("repo-a/uncreated").exists(),
            "dismissal writes must never create a dismissal folder"
        );
        assert!(
            std::fs::read_dir(outside_repo.path())
                .unwrap()
                .next()
                .is_none(),
            "dismissal writes must never follow a symlinked repository folder"
        );
        assert!(
            std::fs::read_dir(outside_app.path())
                .unwrap()
                .next()
                .is_none(),
            "dismissal writes must never follow a symlinked app dismissal folder"
        );
        assert!(
            std::fs::read_dir(&apps_own).unwrap().next().is_none(),
            "dismissals are never written into an app's own folder"
        );

        write_dismissal_update(
            &legacy_dismissed,
            &DismissalUpdate {
                known: dismissals(&[("shared", &["newer"])]),
                repositories: BTreeMap::from([("shared".to_owned(), "repo-b".to_owned())]),
                complete: false,
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(repo_b_x.join("shared.json")).unwrap(),
            r#"{"schema":1,"dismissed":["newer"]}"#
        );
        assert!(repo_a_x.join("shared.json").exists());

        write_dismissal_update(
            &legacy_dismissed,
            &DismissalUpdate {
                known: dismissals(&[("shared", &["from-b"])]),
                repositories: BTreeMap::from([("shared".to_owned(), "repo-b".to_owned())]),
                complete: true,
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(repo_b_x.join("shared.json")).unwrap(),
            r#"{"schema":1,"dismissed":["from-b"]}"#
        );
        assert!(!repo_a_x.join("shared.json").exists());

        write_dismissals(&legacy_dismissed, &Dismissals::new()).unwrap();
        assert!(!repo_b_x.join("shared.json").exists());
    }
}
