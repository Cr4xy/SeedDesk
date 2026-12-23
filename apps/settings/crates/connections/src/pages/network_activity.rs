//! Network activity tab: all automatic checks are opt-in (off until explicitly enabled), and each
//! toggle saves all switches explicitly.

use seeddesk_app_services::localtime::{self, TimeZone};
use seeddesk_app_storage::lock::{HeldLock, LockPurpose};
use seeddesk_control_ui::{Action, Model, Row, View};
use seeddesk_ui::network_activity::{self, Change, Preferences};
use std::{
    ffi::OsString,
    fs::OpenOptions,
    path::{Path, PathBuf},
};

type Read = Box<dyn FnMut() -> Result<Preferences, String> + Send>;
type OfficialRead = Box<
    dyn FnMut() -> Result<(bool, Option<network_activity::OfficialUpdateDocument>), String> + Send,
>;
type OfficialRequest = Box<dyn FnMut() -> Result<(), String> + Send>;
type MaintainerRead = Box<dyn FnMut() -> bool + Send>;

type Save = Box<dyn FnMut(Change) -> Result<Preferences, String> + Send>;

/// A home directory set to nothing names no directory at all.
fn home_of(home: Option<OsString>) -> Result<PathBuf, String> {
    home.filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| crate::service_locale::text(NO_HOME).to_owned())
}
const NO_HOME: &str = "SeedDesk could not find your home directory.";

const WRITER: LockPurpose = LockPurpose::named("network_activity_preferences");

/// Lock uses its own stable inode because publishing replaces only the data file.
fn save(path: &Path, change: Change) -> Result<Preferences, String> {
    save_with_lock(path, change, |file| HeldLock::exclusive_for(file, WRITER))
}

fn save_with_lock(
    path: &Path,
    change: Change,
    acquire: impl FnOnce(std::fs::File) -> std::io::Result<HeldLock>,
) -> Result<Preferences, String> {
    let parent = path.parent().expect("a preferences directory");
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|error| error.to_string())?;
    let _writer = acquire(file).map_err(|error| error.to_string())?;
    let mut preferences = network_activity::read(path)?;
    change.apply(&mut preferences);
    let bytes = serde_json::to_vec_pretty(&preferences).map_err(|error| error.to_string())?;
    seeddesk_atomic_file::write(path, bytes).map_err(|error| error.to_string())?;
    Ok(preferences)
}

const UNREAD_STATUS: &str = "Could not read official update status.";

pub struct Settings {
    read: Read,
    save: Save,
    preferences: Preferences,
    available: bool,
    official_read: OfficialRead,
    official_request: OfficialRequest,
    official_pending: bool,
    official_report: Option<network_activity::OfficialUpdateDocument>,
    /// Why the official update status could not be read, apart from the choices above it.
    official_error: Option<crate::service_locale::DeferredText>,
    zone: TimeZone,
    /// Whether the Mutator published Maintainer Mode as on: only then does
    /// the page offer the checks of SeedDesk's own sources.
    maintainer_read: MaintainerRead,
    maintainer_mode: bool,
    error: Option<crate::service_locale::DeferredText>,
    /// Why the last press did nothing, until the next one: reading the page
    /// again leaves it standing.
    refused: Option<crate::service_locale::DeferredText>,
}

impl Default for Settings {
    fn default() -> Self {
        Self::new()
    }
}

impl Settings {
    pub fn new() -> Self {
        let path = network_activity::user_path();
        let read_path = path.clone();
        let mut settings = Self::with_io(
            Box::new(move || network_activity::read(read_path.as_ref().map_err(Clone::clone)?)),
            Box::new(move |change| save(path.as_ref().map_err(Clone::clone)?, change)),
        );
        settings.official_read = Box::new(|| {
            let home = home_of(std::env::var_os("HOME"))?;
            Ok((
                network_activity::official_check_request(&home).is_file(),
                network_activity::read_official_update(&home)?,
            ))
        });
        settings.official_request = Box::new(|| {
            let home = home_of(std::env::var_os("HOME"))?;
            let request = network_activity::official_check_request(&home);
            std::fs::create_dir_all(request.parent().expect("a state directory"))
                .map_err(|error| error.to_string())?;
            seeddesk_atomic_file::write(request, b"check\n").map_err(|error| error.to_string())
        });
        settings.zone = TimeZone::local();
        settings.maintainer_read = Box::new(|| {
            home_of(std::env::var_os("HOME"))
                .is_ok_and(|home| network_activity::read_maintainer_mode(&home))
        });
        settings
    }

    pub(crate) fn with_io(read: Read, save: Save) -> Self {
        Self {
            read,
            save,
            preferences: Preferences::default(),
            available: false,
            official_read: Box::new(|| Ok((false, None))),
            official_request: Box::new(|| Err("Official update checks are unavailable.".into())),
            official_pending: false,
            official_report: None,
            official_error: None,
            zone: TimeZone::utc(),
            maintainer_read: Box::new(|| false),
            maintainer_mode: false,
            error: None,
            refused: None,
        }
    }

    fn load(&mut self) {
        self.maintainer_mode = (self.maintainer_read)();
        match (self.read)() {
            Ok(preferences) => {
                self.preferences = preferences;
                self.available = true;
                self.error = None;
            }
            Err(error) => {
                self.available = false;
                self.error = Some(crate::service_locale::with_detail(
                    "Network activity preferences could not be read.",
                    error,
                ));
            }
        }
        match (self.official_read)() {
            Ok((pending, report)) => {
                self.official_pending = pending;
                self.official_report = report;
                self.official_error = None;
            }
            Err(error) => {
                self.official_report = None;
                self.official_error =
                    Some(crate::service_locale::with_detail(UNREAD_STATUS, error));
            }
        }
    }

    /// When official updates were last looked for with an answer, as this region writes it.
    fn last_checked(&self) -> Option<String> {
        let checked = self.official_report.as_ref()?.checked_unix?;
        let time = localtime::format(i64::try_from(checked).ok()?, &self.zone);
        Some(crate::service_locale::format(
            "Last successful check: {time}",
            &[("time", &time)],
        ))
    }

    fn official_status(&self) -> String {
        if self.official_error.is_some() {
            return crate::service_locale::text(UNREAD_STATUS).to_owned();
        }
        if self.official_pending {
            return crate::service_locale::text(
                "Official update check requested. Results will appear here and in Warnings.",
            )
            .to_owned();
        }
        let Some(report) = &self.official_report else {
            return crate::service_locale::text(
                "Official SeedDesk updates have not been checked yet.",
            )
            .to_owned();
        };
        if let Some(error) = report.comparison_error.as_ref().or(report.error.as_ref()) {
            return crate::service_locale::format(
                "The last official update check failed: {detail}",
                &[("detail", error.as_str())],
            );
        }
        if report.count == 0 {
            crate::service_locale::text(
                "The last successful check found no incoming official SeedDesk commits.",
            )
            .to_owned()
        } else {
            crate::service_locale::plural(
                "official.incoming",
                report.count,
                &[(
                    "count",
                    &seeddesk_app_services::regional::integer(report.count),
                )],
            )
        }
    }
}

impl Settings {
    /// A check can be asked for once, and only while its answer could be read here.
    fn can_check(&self) -> bool {
        !self.official_pending && self.official_error.is_none()
    }

    /// Why the last press did nothing, or else everything that could not be read.
    fn notice(&self) -> Option<String> {
        let language = seeddesk_app_services::regional::preferences().language;
        let said = match &self.refused {
            Some(refused) => vec![refused.for_language(language)],
            None => self
                .error
                .iter()
                .chain(&self.official_error)
                .map(|error| error.for_language(language))
                .collect(),
        };
        (!said.is_empty()).then(|| said.join("\n"))
    }
}

impl Model for Settings {
    fn view(&self) -> View {
        let mut rows = vec![
                Row::text("scope", crate::service_locale::text("These checks are off until you switch them on. A check you switch on runs during every desktop session, even with Mutator closed.")),
                Row::heading("updates", crate::service_locale::text("Automatic update checks")),
                Row::button("official", crate::service_locale::format("Official SeedDesk update checks: {value}", &[("value", if self.preferences.official_updates { crate::service_locale::text("On") } else { crate::service_locale::text("Off") })]), self.available)
                    .with_action(if self.preferences.official_updates { "disable-official" } else { "enable-official" }),
                Row::text("official-detail", crate::service_locale::text("Contacts github.com/SeedDesk/SeedDesk about once a day, without signing in. Downloads official Git history when it changes and compares it with this checkout. It does not change your branch or running desktop.")),
                Row::button("check-official-now", crate::service_locale::text("Check official SeedDesk updates now"), self.can_check()),
                Row::text("official-status", self.official_status()),
            ];
        rows.extend(
            self.last_checked()
                .map(|checked| Row::text("official-checked", checked)),
        );
        rows.extend([
                Row::button("dependencies", crate::service_locale::format("Dependency update checks: {value}", &[("value", if self.preferences.dependency_updates { crate::service_locale::text("On") } else { crate::service_locale::text("Off") })]), self.available)
                    .with_action(if self.preferences.dependency_updates { "disable-dependencies" } else { "enable-dependencies" }),
                Row::text("dependencies-detail", crate::service_locale::text("Contacts index.crates.io about once a day, and when dependency inputs change, and static.crates.io for a vendored crate's newer release. Requests contain crate names; no sign-in is used.")),
                Row::button("advisories", crate::service_locale::format("Security advisory checks: {value}", &[("value", if self.preferences.security_advisories { crate::service_locale::text("On") } else { crate::service_locale::text("Off") })]), self.available)
                    .with_action(if self.preferences.security_advisories { "disable-advisories" } else { "enable-advisories" }),
                Row::text("advisories-detail", crate::service_locale::text("Asks api.osv.dev about every locked and vendored crate, and services.nvd.nist.gov about the X server's pinned sources, about once a day. Requests name each crate or source and its version; no sign-in is used.")),
                Row::text("coverage", crate::service_locale::text(if self.maintainer_mode {
                    "Maintainer Mode is on in Mutator: dependency and security advisory checks cover SeedDesk itself as well as the apps of your asset repositories, and SeedDesk's Rust release and X server source checks are offered."
                } else {
                    "Dependency and security advisory checks cover the apps of your asset repositories. SeedDesk's own dependencies, Rust release and X server sources are checked only with Maintainer Mode, in Mutator's Settings → General."
                })),
            ]);
        // Rust releases and the X server's sources are SeedDesk's own:
        // their switches appear only with Maintainer Mode, which they
        // also need to run.
        if self.maintainer_mode {
            rows.extend([
                Row::button("rust", crate::service_locale::format("Rust release checks: {value}", &[("value", if self.preferences.rust_releases { crate::service_locale::text("On") } else { crate::service_locale::text("Off") })]), self.available)
                    .with_action(if self.preferences.rust_releases { "disable-rust" } else { "enable-rust" }),
                Row::text("rust-detail", crate::service_locale::text("Contacts static.rust-lang.org at most every six hours after success, or retries after an hour. Only checks when a Rust toolchain store exists. No sign-in is used.")),
                Row::button("native", crate::service_locale::format("X server source checks: {value}", &[("value", if self.preferences.native_sources { crate::service_locale::text("On") } else { crate::service_locale::text("Off") })]), self.available)
                    .with_action(if self.preferences.native_sources { "disable-native" } else { "enable-native" }),
                Row::text("native-detail", crate::service_locale::text("Reads the release listings of xorg.freedesktop.org, archive.mesa3d.org and download.gnome.org about once a day, and downloads a newer release and its signature to verify it. No sign-in is used.")),
                ]);
        }
        rows.extend([
                Row::text("timing", crate::service_locale::text("Changes apply to the next scheduled check, within five minutes. A check already started may finish. Turning these off leaves manual builds and update checks available.")),
                Row::heading("providers", crate::service_locale::text("AI provider usage")),
                Row::text("provider-detail", crate::service_locale::text("In Mutator, Settings → Providers explains each provider's authenticated usage requests and offers a separate usage-polling switch. Enabling a provider permits its normal chat traffic.")),
                Row::heading("other", crate::service_locale::text("Other connections")),
                Row::text("other-detail", crate::service_locale::text("Apps, chat tools, configured Git repositories and builds can make their own connections. These switches control only the automatic checks above. README → Network activity documents destinations and data sent.")),
                Row::button("refresh", crate::service_locale::text("Refresh"), true),
            ]);
        View {
            title: crate::service_locale::text("Network activity").into(),
            rows,
            notice: self.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        self.refused = None;
        self.load();
        if id == "check-official-now" {
            if self.can_check() {
                match (self.official_request)() {
                    Ok(()) => self.official_pending = true,
                    Err(error) => {
                        self.refused = Some(crate::service_locale::with_detail(
                            "Could not request an official update check.",
                            error,
                        ))
                    }
                }
            }
            return;
        }
        if !self.available {
            return;
        }
        let change = match id.as_str() {
            "disable-official" => Change::OfficialUpdates(false),
            "enable-official" => Change::OfficialUpdates(true),
            "disable-dependencies" => Change::DependencyUpdates(false),
            "enable-dependencies" => Change::DependencyUpdates(true),
            "disable-rust" => Change::RustReleases(false),
            "enable-rust" => Change::RustReleases(true),
            "disable-native" => Change::NativeSources(false),
            "enable-native" => Change::NativeSources(true),
            "disable-advisories" => Change::SecurityAdvisories(false),
            "enable-advisories" => Change::SecurityAdvisories(true),
            _ => return,
        };
        match (self.save)(change) {
            Ok(preferences) => self.preferences = preferences,
            Err(error) => {
                self.refused = Some(crate::service_locale::with_detail(
                    "Could not save network activity preferences.",
                    error,
                ))
            }
        }
    }

    fn refresh(&mut self) {
        self.load();
    }

    /// Only a check asked for here changes the page on its own: its result
    /// appears once the desktop has it.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        self.official_pending
            .then_some(seeddesk_control_ui::form::REFRESH_EVERY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn contending_writers_reread_under_the_lock_and_the_last_same_switch_choice_wins() {
        use seeddesk_app_storage::{lock::Acquisition, test_support::Directory};
        use std::sync::mpsc;

        let directory = Directory::new("network-activity-transactions");
        for (index, first_change, second_change, expected) in [
            (
                0,
                Change::DependencyUpdates(false),
                Change::SecurityAdvisories(false),
                Preferences {
                    dependency_updates: false,
                    security_advisories: false,
                    ..Preferences::ENABLED
                },
            ),
            (
                1,
                Change::RustReleases(false),
                Change::RustReleases(true),
                Preferences::ENABLED,
            ),
            (
                2,
                Change::RustReleases(true),
                Change::RustReleases(false),
                Preferences {
                    rust_releases: false,
                    ..Preferences::ENABLED
                },
            ),
        ] {
            let path = directory.join(format!("{index}.json"));
            seeddesk_atomic_file::write(&path, serde_json::to_vec(&Preferences::ENABLED).unwrap())
                .unwrap();
            std::thread::scope(|scope| {
                let (entered, entrance) = mpsc::channel();
                let (proceed, permission) = mpsc::channel();
                let first_path = &path;
                let first = scope.spawn(move || {
                    save_with_lock(first_path, first_change, |file| {
                        let held = HeldLock::exclusive_for(file, WRITER)?;
                        entered.send(()).unwrap();
                        permission.recv().map_err(std::io::Error::other)?;
                        Ok(held)
                    })
                });
                entrance.recv().unwrap();
                let (waiting, contention) = mpsc::channel();
                let second_path = &path;
                let second = scope.spawn(move || {
                    save_with_lock(second_path, second_change, |file| {
                        let file = HeldLock::try_exclusive_for(file, WRITER)?
                            .expect_err("the first transaction still owns the writer lock");
                        waiting.send(()).unwrap();
                        HeldLock::exclusive_for(file, WRITER)
                    })
                });
                contention.recv().unwrap();
                // Both saves have entered, and the second has met the real
                // held kernel lock before the first reads or publishes.
                proceed.send(()).unwrap();
                let mut first_expected = Preferences::ENABLED;
                first_change.apply(&mut first_expected);
                assert_eq!(first.join().unwrap().unwrap(), first_expected);
                assert_eq!(second.join().unwrap().unwrap(), expected);
            });
            assert_eq!(network_activity::read(&path).unwrap(), expected);
            let lock_path = path.with_extension("lock");
            assert_eq!(
                Acquisition::published(&lock_path).unwrap().purpose,
                WRITER.as_str()
            );
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(lock_path)
                .unwrap();
            assert!(
                HeldLock::try_exclusive_for(file, WRITER).unwrap().is_ok(),
                "both writers released ownership"
            );
        }
    }

    #[test]
    fn the_locked_save_refuses_unreadable_documents_without_replacing_them() {
        let directory =
            seeddesk_app_storage::test_support::Directory::new("network-activity-refusal");
        let path = directory.join("preferences.json");
        for body in [
            b"broken".as_slice(),
            br#"{"schema":2,"rust_releases":true}"#,
        ] {
            seeddesk_atomic_file::write(&path, body).unwrap();
            assert!(save(&path, Change::RustReleases(false)).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), body);
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            save(&path, Change::OfficialUpdates(true)).unwrap(),
            Preferences {
                official_updates: true,
                ..Preferences::DISABLED
            }
        );
    }

    #[test]
    fn the_page_publishes_the_merged_reply_including_another_writers_choice() {
        let mut page = Settings::with_io(
            Box::new(|| Ok(Preferences::ENABLED)),
            Box::new(|change| {
                assert_eq!(change, Change::RustReleases(false));
                let mut current = Preferences {
                    dependency_updates: false,
                    ..Preferences::ENABLED
                };
                change.apply(&mut current);
                Ok(current)
            }),
        );
        page.refresh();
        seeddesk_settings_ui::test_support::form_helpers::press(&mut page, "disable-rust");
        assert!(!page.preferences.rust_releases);
        assert!(!page.preferences.dependency_updates);
        assert!(page.preferences.official_updates);
        assert!(page.view().notice.is_none());
    }

    fn in_memory(initial: Preferences) -> (Settings, Arc<Mutex<Preferences>>) {
        let stored = Arc::new(Mutex::new(initial));
        let read = Arc::clone(&stored);
        let saved = Arc::clone(&stored);
        let page = Settings::with_io(
            Box::new(move || Ok(*read.lock().unwrap())),
            Box::new(move |change| {
                let mut preferences = saved.lock().unwrap();
                change.apply(&mut preferences);
                Ok(*preferences)
            }),
        );
        (page, stored)
    }

    #[test]
    fn official_checks_are_independent_and_an_explicit_check_does_not_enable_them() {
        use seeddesk_settings_ui::test_support::form_helpers::press;
        let (mut page, stored) = in_memory(Preferences::DISABLED);
        let requests = Arc::new(Mutex::new(0));
        let requested = Arc::clone(&requests);
        page.official_request = Box::new(move || {
            *requested.lock().unwrap() += 1;
            Ok(())
        });
        page.refresh();
        assert!(format!("{:?}", page.view().rows).contains("Official SeedDesk update checks: Off"));
        press(&mut page, "check-official-now");
        assert_eq!(*requests.lock().unwrap(), 1);
        assert_eq!(*stored.lock().unwrap(), Preferences::DISABLED);
        assert!(page.official_pending);
        press(&mut page, "enable-official");
        assert_eq!(
            *stored.lock().unwrap(),
            Preferences {
                official_updates: true,
                ..Preferences::DISABLED
            }
        );
        press(&mut page, "disable-official");
        assert_eq!(*stored.lock().unwrap(), Preferences::DISABLED);
    }

    #[test]
    fn choices_survive_reopening_and_a_failed_save_keeps_the_published_choice() {
        use seeddesk_settings_ui::test_support::form_helpers::press;
        let (mut page, stored) = in_memory(Preferences::ENABLED);
        page.refresh();
        press(&mut page, "disable-dependencies");
        assert!(!stored.lock().unwrap().dependency_updates);
        assert!(stored.lock().unwrap().rust_releases);
        page.save = Box::new(|_| Err("disk refused the write".into()));
        press(&mut page, "disable-rust");
        assert!(page.preferences.rust_releases);
        assert!(page.view().notice.unwrap().contains("disk refused"));
        let read = Arc::clone(&stored);
        let mut reopened = Settings::with_io(
            Box::new(move || Ok(*read.lock().unwrap())),
            Box::new(|_| panic!("reopening must not write preferences")),
        );
        reopened.refresh();
        assert!(!reopened.preferences.dependency_updates);
        assert!(reopened.preferences.rust_releases);
    }

    #[test]
    fn source_and_advisory_checks_switch_independently() {
        use seeddesk_settings_ui::test_support::form_helpers::press;
        let (mut page, stored) = in_memory(Preferences::ENABLED);
        page.maintainer_read = Box::new(|| true);
        page.refresh();
        for id in ["disable-native", "disable-advisories"] {
            press(&mut page, id);
        }
        let preferences = *stored.lock().unwrap();
        assert!(!preferences.native_sources && !preferences.security_advisories);
        assert!(preferences.dependency_updates && preferences.rust_releases);
        let view = page.view();
        for (row, label) in [
            ("native", "X server source checks: Off"),
            ("advisories", "Security advisory checks: Off"),
        ] {
            assert!(
                view.rows
                    .iter()
                    .any(|candidate| format!("{candidate:?}").contains(row)
                        && format!("{candidate:?}").contains(label)),
                "{label} missing"
            );
        }
        press(&mut page, "enable-advisories");
        assert!(stored.lock().unwrap().security_advisories);
    }

    /// A fresh installation has no saved choices: the tab says every check
    /// is off until switched on, and one press switches exactly that check
    /// on and saves every switch, so the saved document needs no default.
    #[test]
    fn every_check_is_off_until_switched_on_and_one_press_switches_one_on() {
        let saved = Arc::new(Mutex::new(None));
        let into = Arc::clone(&saved);
        let home = std::env::temp_dir().join(format!(
            "settings-network-activity-never-saved-{}",
            std::process::id()
        ));
        let mut page = Settings::with_io(
            Box::new(move || network_activity::read(&network_activity::path_for_home(&home))),
            Box::new(move |change| {
                let mut preferences = Preferences::default();
                change.apply(&mut preferences);
                *into.lock().unwrap() = Some(preferences);
                Ok(preferences)
            }),
        );
        page.refresh();
        let view = page.view();
        assert!(view.notice.is_none(), "{:?}", view.notice);
        let rows = format!("{:?}", view.rows);
        assert!(rows.contains("These checks are off until you switch them on."));
        // Without Maintainer Mode only the checks that cover the asset
        // repositories' apps are offered, and the page says what else exists.
        for label in [
            "Dependency update checks: Off",
            "Security advisory checks: Off",
            "SeedDesk's own dependencies, Rust release and X server sources are checked only with Maintainer Mode",
        ] {
            assert!(rows.contains(label), "{label} missing");
        }
        for hidden in [
            "Rust release checks",
            "X server source checks",
            "static.rust-lang.org",
            "xorg.freedesktop.org",
        ] {
            assert!(
                !rows.contains(hidden),
                "{hidden} is offered without Maintainer Mode"
            );
        }
        page.maintainer_read = Box::new(|| true);
        page.refresh();
        let rows = format!("{:?}", page.view().rows);
        for label in [
            "Dependency update checks: Off",
            "Rust release checks: Off",
            "X server source checks: Off",
            "Security advisory checks: Off",
            "Maintainer Mode is on in Mutator",
        ] {
            assert!(rows.contains(label), "{label} missing");
        }
        for destination in [
            "index.crates.io",
            "static.crates.io",
            "static.rust-lang.org",
            "xorg.freedesktop.org",
            "archive.mesa3d.org",
            "download.gnome.org",
            "services.nvd.nist.gov",
            "api.osv.dev",
        ] {
            assert!(rows.contains(destination), "{destination} is not named");
        }

        seeddesk_settings_ui::test_support::form_helpers::press(&mut page, "enable-rust");
        let written = saved.lock().unwrap().expect("the press saves the choices");
        assert_eq!(
            written,
            Preferences {
                rust_releases: true,
                ..Preferences::DISABLED
            }
        );
        let document: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec_pretty(&written).unwrap()).unwrap();
        for switch in [
            "dependency_updates",
            "rust_releases",
            "native_sources",
            "security_advisories",
        ] {
            assert!(document[switch].is_boolean(), "{switch} is not recorded");
        }
    }
    #[test]
    fn german_network_activity_controls_keep_operation_and_service_error_bytes() {
        use seeddesk_locale::Language;
        let raw = "Save {error} ä external failure";
        let mut page = Settings::with_io(
            Box::new(|| Ok(Preferences::ENABLED)),
            Box::new(move |_| Err(raw.into())),
        );
        page.maintainer_read = Box::new(|| true);
        page.refresh();
        crate::service_locale::in_language(Language::German, || {
            let view = page.view();
            assert!(view
                .rows
                .iter()
                .any(|row| row.id == "rust" && row.label == "Rust-Versionsprüfung: Ein"));
            seeddesk_settings_ui::test_support::form_helpers::press(&mut page, "disable-rust");
            assert!(page.preferences.rust_releases);
            assert_eq!(page.view().notice.unwrap(), format!("Die Einstellungen zur Netzwerkaktivität konnten nicht gespeichert werden. {raw}"));
        });
        crate::service_locale::in_language(Language::English, || {
            assert!(page.view().notice.unwrap().ends_with(raw));
        });
    }

    #[test]
    fn only_a_requested_check_is_looked_for_and_a_refused_change_stays_explained() {
        use seeddesk_settings_ui::test_support::form_helpers::press;
        let mut page = Settings::with_io(
            Box::new(|| Ok(Preferences::ENABLED)),
            Box::new(|_| Err("The disk is full.".into())),
        );
        page.refresh();
        assert_eq!(page.refresh_within(), None);
        press(&mut page, "disable-rust");
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("The disk is full.")));
        press(&mut page, "refresh");
        assert!(page.view().notice.is_none());

        page.official_read = Box::new(|| Ok((true, None)));
        page.refresh();
        assert!(page.refresh_within().is_some());
        page.official_read = Box::new(|| Ok((false, None)));
        page.refresh();
        assert_eq!(page.refresh_within(), None);
    }

    fn report(count: u64, checked_unix: Option<u64>) -> network_activity::OfficialUpdateDocument {
        serde_json::from_value(serde_json::json!({
            "schema": 1,
            "root": "/repo",
            "upstream": "upstream",
            "checked_unix": checked_unix,
            "count": count,
        }))
        .unwrap()
    }

    fn label(page: &Settings, id: &str) -> Option<String> {
        let view = page.view();
        view.rows
            .into_iter()
            .find(|row| row.id == id)
            .map(|row| row.label)
    }

    #[test]
    fn the_official_status_stands_under_its_button_with_the_time_as_the_region_writes_it() {
        use seeddesk_app_services::regional::with_preferences;
        use seeddesk_locale::{Language, Preferences as Regional, Region};
        let (mut page, _) = in_memory(Preferences::ENABLED);
        page.refresh();
        let ids = |page: &Settings| -> Vec<String> {
            page.view().rows.into_iter().map(|row| row.id).collect()
        };
        let shown = ids(&page);
        let button = shown.iter().position(|id| id == "check-official-now");
        let button = button.unwrap();
        assert_eq!(shown[button + 1], "official-status");
        assert!(!shown.contains(&"official-checked".to_owned()));
        assert_eq!(
            shown.iter().filter(|id| *id == "official-status").count(),
            1
        );

        // 15:04 UTC, read in a zone two hours ahead of it.
        page.zone = TimeZone::fixed(7200);
        page.official_read = Box::new(|| Ok((false, Some(report(1, Some(1_767_366_240))))));
        page.refresh();
        assert_eq!(ids(&page)[button + 2], "official-checked");
        let mut written = Vec::new();
        for (language, region, wording) in [
            (
                Language::English,
                Region::UnitedStates,
                "Last successful check: ",
            ),
            (
                Language::German,
                Region::Germany,
                "Letzte erfolgreiche Prüfung: ",
            ),
        ] {
            let preferences = Regional {
                language,
                region: Some(region),
                ..Default::default()
            };
            with_preferences(&preferences, || {
                let checked = label(&page, "official-checked").unwrap();
                let time = checked.strip_prefix(wording).expect(wording).to_owned();
                assert_eq!(time, localtime::format(1_767_366_240, &page.zone));
                written.push(time);
            });
        }
        assert_ne!(written[0], written[1], "each region writes it its own way");
        assert!(written[1].contains("17:04"), "{written:?}");
    }

    #[test]
    fn one_incoming_commit_is_one_commit() {
        use seeddesk_locale::Language;
        let (mut page, _) = in_memory(Preferences::ENABLED);
        for (count, english, german) in [
            (
                1,
                "found 1 incoming official SeedDesk commit. ",
                "hat 1 neuen offiziellen SeedDesk-Commit gefunden.",
            ),
            (
                2,
                "found 2 incoming official SeedDesk commits. ",
                "hat 2 neue offizielle SeedDesk-Commits gefunden.",
            ),
        ] {
            page.official_read = Box::new(move || Ok((false, Some(report(count, None)))));
            page.refresh();
            for (language, words) in [(Language::English, english), (Language::German, german)] {
                crate::service_locale::in_language(language, || {
                    let status = label(&page, "official-status").unwrap();
                    assert!(status.contains(words), "{status}");
                });
            }
        }
    }

    #[test]
    fn an_unreadable_official_report_takes_away_the_check_and_hides_no_other_failure() {
        let requests = Arc::new(Mutex::new(0));
        let requested = Arc::clone(&requests);
        let mut page = Settings::with_io(
            Box::new(|| Err("choices unreadable".into())),
            Box::new(|_| panic!("nothing is saved")),
        );
        page.official_request = Box::new(move || {
            *requested.lock().unwrap() += 1;
            Ok(())
        });
        page.official_read = Box::new(|| Err("report unreadable".into()));
        page.refresh();
        let view = page.view();
        assert_eq!(
            view.notice.as_deref(),
            Some("Network activity preferences could not be read. choices unreadable\nCould not read official update status. report unreadable")
        );
        let check = view.rows.iter().find(|row| row.id == "check-official-now");
        assert!(!check.unwrap().enabled);
        assert_eq!(
            label(&page, "official-status").as_deref(),
            Some("Could not read official update status.")
        );
        let press = seeddesk_settings_ui::test_support::form_helpers::press;
        press(&mut page, "check-official-now");
        assert_eq!(*requests.lock().unwrap(), 0);

        page.official_read = Box::new(|| Ok((false, None)));
        page.refresh();
        assert_eq!(
            page.view().notice.as_deref(),
            Some("Network activity preferences could not be read. choices unreadable")
        );
        press(&mut page, "check-official-now");
        assert_eq!(*requests.lock().unwrap(), 1);
    }

    #[test]
    fn an_empty_home_is_no_home() {
        assert_eq!(
            home_of(Some("/home/me".into())).unwrap(),
            Path::new("/home/me")
        );
        for home in [None, Some(OsString::new())] {
            assert_eq!(home_of(home).unwrap_err(), NO_HOME);
        }
    }
}
