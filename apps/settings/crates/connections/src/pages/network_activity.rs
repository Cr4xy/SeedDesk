//! Network activity tab: all automatic checks are opt-in (off until explicitly enabled), and each
//! toggle saves all switches explicitly.

use seeddesk_app_storage::lock::{HeldLock, LockPurpose};
use seeddesk_control_ui::{Action, Model, Row, View};
use seeddesk_ui::network_activity::{self, Change, Preferences};
use std::{fs::OpenOptions, path::Path};

type Read = Box<dyn FnMut() -> Result<Preferences, String> + Send>;
type OfficialRead = Box<
    dyn FnMut() -> Result<(bool, Option<network_activity::OfficialUpdateDocument>), String> + Send,
>;
type OfficialRequest = Box<dyn FnMut() -> Result<(), String> + Send>;
type MaintainerRead = Box<dyn FnMut() -> bool + Send>;

type Save = Box<dyn FnMut(Change) -> Result<Preferences, String> + Send>;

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

pub struct Settings {
    read: Read,
    save: Save,
    preferences: Preferences,
    available: bool,
    official_read: OfficialRead,
    official_request: OfficialRequest,
    official_pending: bool,
    official_report: Option<network_activity::OfficialUpdateDocument>,
    /// Whether the Mutator published Maintainer Mode as on: only then does
    /// the page offer the checks of SeedDesk's own sources.
    maintainer_read: MaintainerRead,
    maintainer_mode: bool,
    error: Option<crate::service_locale::DeferredText>,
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
            let home = std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .ok_or_else(|| "SeedDesk could not find your home directory.".to_owned())?;
            Ok((
                network_activity::official_check_request(&home).is_file(),
                network_activity::read_official_update(&home)?,
            ))
        });
        settings.official_request = Box::new(|| {
            let home = std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .ok_or_else(|| "SeedDesk could not find your home directory.".to_owned())?;
            let request = network_activity::official_check_request(&home);
            std::fs::create_dir_all(request.parent().expect("a state directory"))
                .map_err(|error| error.to_string())?;
            seeddesk_atomic_file::write(request, b"check\n").map_err(|error| error.to_string())
        });
        settings.maintainer_read = Box::new(|| {
            std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .is_some_and(|home| network_activity::read_maintainer_mode(Path::new(&home)))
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
            maintainer_read: Box::new(|| false),
            maintainer_mode: false,
            error: None,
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
            }
            Err(error) => {
                self.error = Some(crate::service_locale::with_detail(
                    "Could not read official update status.",
                    error,
                ))
            }
        }
    }

    fn official_status(&self) -> String {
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
            crate::service_locale::format("The last successful check found {count} incoming official SeedDesk commits. Open Warnings to review and integrate them.", &[("count", &seeddesk_app_services::regional::integer(report.count))])
        }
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
                Row::button("check-official-now", crate::service_locale::text("Check official SeedDesk updates now"), !self.official_pending),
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
            ];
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
                Row::text("official-status", self.official_status()),
            ]);
        View {
            title: crate::service_locale::text("Network activity").into(),
            rows,
            notice: self.error.as_ref().map(|error| {
                error.for_language(seeddesk_app_services::regional::preferences().language)
            }),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        self.load();
        if id == "check-official-now" {
            if !self.official_pending {
                match (self.official_request)() {
                    Ok(()) => self.official_pending = true,
                    Err(error) => {
                        self.error = Some(crate::service_locale::with_detail(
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
                self.error = Some(crate::service_locale::with_detail(
                    "Could not save network activity preferences.",
                    error,
                ))
            }
        }
    }

    fn refresh(&mut self) {
        self.load();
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
}
