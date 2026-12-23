//! Desktop-owned dictation settings form over the authenticated app-service relay (desktop
//! generation stores preferences, runs the dictation helper, and reports model download progress).
//! Runs on its own actor, never on the window's thread.

use crate::localization::{message, text as t, Failure};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::{Action, DropdownOption, Model, Row, View};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SERVICE: &str = "dictation";
const SERVICE_VERSION: u32 = 1;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request<'a> {
    Query {
        service: &'static str,
        version: u32,
    },
    Set {
        service: &'static str,
        version: u32,
        enabled: bool,
        model: &'a str,
        language: &'a str,
    },
    Retry {
        service: &'static str,
        version: u32,
    },
    Remove {
        service: &'static str,
        version: u32,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Download {
    Off,
    Starting,
    Downloading { done: u64, total: u64 },
    Ready,
    Failed { problem: String },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Dictation {
        version: u32,
        enabled: bool,
        model: String,
        language: String,
        download: Download,
        hold: Option<String>,
        toggle: Option<String>,
    },
    Refused {
        version: u32,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub enabled: bool,
    pub model: String,
    pub language: String,
    pub download: Download,
    pub hold: Option<String>,
    pub toggle: Option<String>,
}

type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}

#[cfg(test)]
fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live desktop".into(),
    ))
}

/// The folder the dictation helper keeps its downloaded models in (`Store::of_account` in
/// `apps/dictation`).
#[cfg(not(test))]
fn account_models() -> Option<PathBuf> {
    seeddesk_app_storage::homes::Home::Data
        .of_session()
        .map(|data| data.join("seeddesk").join("dictation"))
}

#[cfg(test)]
fn account_models() -> Option<PathBuf> {
    None
}

/// Whether any model, or part of one, takes up disk space in `models`: its directories hold
/// nothing but their lock files otherwise.
fn holds_a_model(models: &Path) -> bool {
    let files = |directory: PathBuf| {
        std::fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .any(|file| file.file_name() != ".lock")
    };
    std::fs::read_dir(models)
        .into_iter()
        .flatten()
        .flatten()
        .any(|model| files(model.path()))
}

const ON: &str = "dictation-on";
const MODEL: &str = "dictation-model:";
const LANGUAGE: &str = "dictation-language:";
const RETRY: &str = "dictation-retry";
const REMOVE: &str = "dictation-remove";
const REFRESH: &str = "dictation-refresh";

const MODELS: [(&str, &str); 3] = [
    ("fast", "Fast: 43 MB download, hears less well"),
    ("balanced", "Balanced: 79 MB download (recommended)"),
    ("accurate", "Accurate: 252 MB download, slower"),
];

/// The languages, by the model's codes, each named in its own words so it
/// can be found whatever the interface language. Only automatic recognition
/// is named in the interface language.
const LANGUAGES: [(&str, &str); 14] = [
    ("en", "English"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("pt", "Português"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("tr", "Türkçe"),
    ("zh", "中文"),
    ("ko", "한국어"),
    ("ja", "日本語"),
];

pub struct Dictation {
    relay: Relay,
    preferences: Option<Preferences>,
    error: Option<Failure>,
    /// Where the helper keeps its models, if this session names a data folder.
    models: Option<PathBuf>,
    /// Whether `models` held one when last looked at.
    downloaded: bool,
    /// The person asked for the model to go, and it was still there when last looked at.
    removing: bool,
    /// The model could not be deleted from disk.
    stuck: bool,
}

impl Default for Dictation {
    fn default() -> Self {
        Self::with_relay(Box::new(relay))
    }
}

impl Dictation {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn with_relay(relay: Relay) -> Self {
        Self {
            relay,
            preferences: None,
            error: None,
            models: account_models(),
            downloaded: false,
            removing: false,
            stuck: false,
        }
    }

    /// Looks whether a model is on disk, finishing a removal the person asked for. The helper
    /// deletes its models itself as it quits; this deletes what it left, and everything when
    /// dictation was off already and no helper runs.
    fn look_at_models(&mut self, finish_removal: bool) {
        let Some(models) = &self.models else {
            self.removing = false;
            return;
        };
        self.downloaded = holds_a_model(models);
        let off = self.preferences.as_ref().is_some_and(|p| !p.enabled);
        if self.downloaded && self.removing && finish_removal && off {
            if let Err(error) = std::fs::remove_dir_all(models) {
                eprintln!("settings: cannot delete the speech model: {error}");
            }
            self.downloaded = holds_a_model(models);
            self.stuck = self.downloaded;
            self.removing = false;
        }
        if !self.downloaded || !off {
            self.removing = false;
            self.stuck = false;
        }
    }

    /// Deletes the model, turning dictation off first. The desktop can ask only a running helper
    /// to delete its model, so with dictation off this page does it.
    fn remove(&mut self) {
        self.query();
        if self.error.is_some() {
            return;
        }
        let on = self.preferences.as_ref().is_some_and(|p| p.enabled);
        if on {
            self.call(&Request::Remove {
                service: SERVICE,
                version: SERVICE_VERSION,
            });
            if self.error.is_some() {
                return;
            }
        }
        self.removing = true;
        self.look_at_models(!on);
    }

    fn query(&mut self) {
        self.call(&Request::Query {
            service: SERVICE,
            version: SERVICE_VERSION,
        });
    }

    fn call(&mut self, request: &Request<'_>) {
        let changes = !matches!(request, Request::Query { .. });
        match self.answer(request, changes) {
            Ok(preferences) => {
                self.preferences = Some(preferences);
                self.error = None;
            }
            // What the desktop last said stays on the page beside the reason it did not answer.
            Err(failure) => self.error = Some(failure),
        }
    }

    fn answer(&mut self, request: &Request<'_>, changes: bool) -> Result<Preferences, Failure> {
        let body = serde_json::to_vec(request).expect("serialize a dictation request");
        let answer = (self.relay)(&body).map_err(|failure| match failure {
            NoAnswer::StillWorking(reason) if changes => {
                eprintln!("settings: dictation change unconfirmed: {reason}");
                Failure::owned(
                    "SeedDesk did not confirm this change in time. Press Refresh to see what is in use.",
                    &[],
                )
            }
            NoAnswer::StillWorking(reason) | NoAnswer::Unreachable(reason) => {
                eprintln!("settings: dictation request failed: {reason}");
                Failure::owned(
                    "SeedDesk could not be reached to change dictation. Press Refresh to try again.",
                    &[],
                )
            }
        })?;
        match serde_json::from_slice::<Reply>(&answer) {
            Ok(Reply::Dictation {
                version: SERVICE_VERSION,
                enabled,
                model,
                language,
                download,
                hold,
                toggle,
            }) => Ok(Preferences {
                enabled,
                model,
                language,
                download,
                hold,
                toggle,
            }),
            Ok(Reply::Refused {
                version: SERVICE_VERSION,
                reason,
            }) => Err(Failure::External(reason)),
            Ok(Reply::Dictation { version, .. } | Reply::Refused { version, .. }) => {
                eprintln!("settings: dictation service answered at version {version}");
                Err(Self::unknown())
            }
            Err(error) => {
                eprintln!("settings: cannot read dictation answer: {error}");
                Err(Self::unknown())
            }
        }
    }

    fn unknown() -> Failure {
        Failure::owned(
            "This desktop does not offer dictation yet. Restart SeedDesk to use it.",
            &[],
        )
    }

    fn set(&mut self, change: impl FnOnce(&mut Preferences)) {
        let Some(mut wanted) = self.preferences.clone() else {
            return;
        };
        change(&mut wanted);
        self.call(&Request::Set {
            service: SERVICE,
            version: SERVICE_VERSION,
            enabled: wanted.enabled,
            model: &wanted.model,
            language: &wanted.language,
        });
    }

    /// What the page says about the model, and whether it is a failure.
    fn download_words(download: &Download) -> Option<(String, bool)> {
        let megabytes = |bytes: u64| ((bytes + 500_000) / 1_000_000).to_string();
        match download {
            Download::Off => None,
            Download::Starting => Some((t("Dictation is starting.").to_owned(), false)),
            Download::Downloading { done, total } => Some((
                message(
                    "dictation-downloading",
                    &[("done", &megabytes(*done)), ("total", &megabytes(*total))],
                ),
                false,
            )),
            Download::Ready => Some((
                t("The speech model is ready. Dictation is on.").to_owned(),
                false,
            )),
            Download::Failed { problem } => Some((
                match problem.as_str() {
                    "network" => t("The speech model could not be downloaded. Check that this computer is online, then press Try again."),
                    "disk" => t("The speech model could not be saved. Free some disk space, then press Try again."),
                    "damaged" => t("The downloaded speech model was damaged. Press Try again to download it again."),
                    _ => t("The speech model could not be opened. Press Try again to download it again."),
                }
                .to_owned(),
                true,
            )),
        }
    }
}

impl Model for Dictation {
    fn view(&self) -> View {
        let loaded = self.preferences.is_some();
        let preferences = self.preferences.clone().unwrap_or(Preferences {
            enabled: false,
            model: "balanced".into(),
            language: "auto".into(),
            download: Download::Off,
            hold: None,
            toggle: None,
        });
        let unbound = t("no keys");
        let mut rows = vec![
            Row::text(
                "dictation-how",
                message(
                    "dictation-how",
                    &[
                        ("hold", preferences.hold.as_deref().unwrap_or(unbound)),
                        ("toggle", preferences.toggle.as_deref().unwrap_or(unbound)),
                    ],
                ),
            ),
            Row::text(
                "dictation-private",
                t("Speech is turned into text on this computer. Nothing you say is sent anywhere."),
            ),
            Row::check(
                ON,
                t("Use dictation"),
                loaded && preferences.enabled,
                loaded,
            ),
            Row::text(
                "dictation-download",
                t("Turning dictation on downloads the speech model once, from Hugging Face. Nothing is downloaded while dictation is off."),
            ),
        ];
        let under = rows.len() - 1;
        let languages: Vec<DropdownOption> = std::iter::once(DropdownOption::new(
            format!("{LANGUAGE}auto"),
            t("Recognize the language automatically"),
        ))
        .chain(
            LANGUAGES
                .iter()
                .map(|(code, name)| DropdownOption::new(format!("{LANGUAGE}{code}"), *name)),
        )
        .collect();
        let chosen_language = std::iter::once("auto")
            .chain(LANGUAGES.iter().map(|(code, _)| *code))
            .position(|code| code == preferences.language);
        rows.push(Row::dropdown(
            "dictation-language",
            t("Language you speak"),
            languages,
            chosen_language,
            loaded,
        ));
        let models: Vec<DropdownOption> = MODELS
            .iter()
            .map(|(name, label)| DropdownOption::new(format!("{MODEL}{name}"), t(label)))
            .collect();
        let chosen_model = MODELS
            .iter()
            .position(|(name, _)| *name == preferences.model);
        rows.push(Row::dropdown(
            "dictation-model",
            t("Speech model"),
            models,
            chosen_model,
            loaded,
        ));
        let words = Self::download_words(&preferences.download);
        let failed = words.as_ref().is_some_and(|(_, failed)| *failed);
        rows.push(Row::button(RETRY, t("Try again"), loaded && failed));
        rows.push(Row::button(
            REMOVE,
            if loaded && !preferences.enabled {
                crate::service_locale::text("Delete the speech model")
            } else {
                t("Turn off and delete the speech model")
            },
            loaded
                && !self.removing
                && if preferences.enabled {
                    matches!(
                        preferences.download,
                        Download::Ready | Download::Failed { .. }
                    )
                } else {
                    self.downloaded
                },
        ));
        for row in &mut rows[under..] {
            row.indent = 1;
        }
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        // Below every control, so a line that comes, goes or wraps differently moves none of them.
        if let Some((words, false)) = &words {
            rows.push(Row::text("dictation-state", words.clone()));
        }
        // A failed download is the one thing here asking for attention, so
        // it stands in the notice band; everything else is the page itself.
        let notice = self
            .error
            .as_ref()
            .map(Failure::render)
            .or_else(|| {
                self.stuck.then(|| {
                    crate::service_locale::text(
                        "The speech model could not be deleted. Press Delete the speech model to try again.",
                    )
                    .to_owned()
                })
            })
            .or_else(|| words.filter(|(_, failed)| *failed).map(|(words, _)| words));
        View {
            title: t("Dictation").into(),
            rows,
            notice,
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        if id == REFRESH {
            self.refresh();
            return;
        }
        if self.preferences.is_none() {
            return;
        }
        match id.as_str() {
            ON => self.set(|wanted| wanted.enabled = !wanted.enabled),
            RETRY => self.call(&Request::Retry {
                service: SERVICE,
                version: SERVICE_VERSION,
            }),
            REMOVE => {
                self.remove();
                return;
            }
            other => {
                if let Some(model) = other.strip_prefix(MODEL) {
                    let model = model.to_owned();
                    self.set(|wanted| wanted.model = model);
                } else if let Some(language) = other.strip_prefix(LANGUAGE) {
                    let language = language.to_owned();
                    self.set(|wanted| wanted.language = language);
                }
            }
        }
        self.look_at_models(false);
    }

    fn refresh(&mut self) {
        self.query();
        self.look_at_models(true);
    }

    /// A download or removal under way is followed closely enough to see it move; nothing else
    /// here changes unless the person changes it.
    fn refresh_within(&self) -> Option<Duration> {
        let downloading = matches!(
            self.preferences.as_ref().map(|p| &p.download),
            Some(Download::Downloading { .. } | Download::Starting)
        );
        (downloading || self.removing).then_some(Duration::from_secs(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use seeddesk_settings_ui::test_support::{
        form_helpers::{press, require_row as row},
        relay,
    };

    fn desktop(answers: Vec<serde_json::Value>) -> (Dictation, relay::Calls) {
        let (relay, asked) = relay::queued(
            answers
                .into_iter()
                .map(|answer| Ok(serde_json::to_vec(&answer).unwrap()))
                .collect::<Vec<_>>(),
        );
        (Dictation::with_relay(relay), asked)
    }

    fn reply(enabled: bool, download: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "result": "dictation", "version": 1, "enabled": enabled,
            "model": "balanced", "language": "auto", "download": download,
            "hold": "Super+H", "toggle": "Super+Shift+H",
        })
    }

    #[test]
    fn turning_dictation_on_asks_the_desktop_and_shows_the_download() {
        let (mut page, asked) = desktop(vec![
            reply(false, serde_json::json!({ "state": "off" })),
            reply(
                true,
                serde_json::json!({ "state": "downloading", "done": 39_700_000, "total": 79_375_095 }),
            ),
        ]);
        page.refresh();
        let view = page.view();
        assert!(
            view.rows.iter().all(|row| row.label != view.title),
            "the window's header names the page already"
        );
        crate::test_support::keep_form_at_every_size(&view);
        assert!(row(&view, ON).enabled);
        assert_eq!(
            row(&view, ON).kind,
            seeddesk_control_ui::RowKind::Check(false)
        );
        assert_eq!(row(&view, "dictation-language").indent, 1);
        assert!(!row(&view, REMOVE).enabled, "nothing to delete while off");
        press(&mut page, ON);
        assert_eq!(
            asked.lock().unwrap()[1],
            serde_json::json!({ "operation": "set", "service": "dictation", "version": 1,
                                "enabled": true, "model": "balanced", "language": "auto" })
        );
        let view = page.view();
        assert_eq!(view.notice, None);
        assert_eq!(
            row(&view, "dictation-state").label,
            "Downloading the speech model: 40 of 79 MB."
        );
        assert_eq!(page.refresh_within(), Some(Duration::from_secs(1)));
    }

    fn models(directory: &seeddesk_app_storage::test_support::Directory) -> PathBuf {
        directory.write("dictation/whisper-base/.lock", "");
        directory.write("dictation/whisper-base/encoder.onnx", "model");
        directory.join("dictation")
    }

    #[test]
    fn a_model_left_by_dictation_that_is_off_can_be_deleted_without_turning_it_on() {
        let directory =
            seeddesk_app_storage::test_support::Directory::new("settings-dictation-off");
        let off = || reply(false, serde_json::json!({ "state": "off" }));
        let (mut page, asked) = desktop(vec![off(), off()]);
        page.models = Some(models(&directory));
        page.refresh();
        let view = page.view();
        assert!(row(&view, REMOVE).enabled);
        assert_eq!(row(&view, REMOVE).label, "Delete the speech model");
        assert_eq!(page.refresh_within(), None);
        press(&mut page, REMOVE);
        assert!(!directory.join("dictation").exists());
        assert!(
            asked
                .lock()
                .unwrap()
                .iter()
                .all(|request| request["operation"] == "query"),
            "the desktop has no helper to ask"
        );
        let view = page.view();
        assert_eq!(view.notice, None);
        assert!(!row(&view, REMOVE).enabled);
        assert_eq!(page.refresh_within(), None);
    }

    #[test]
    fn turning_off_and_deleting_is_followed_until_the_model_is_gone() {
        let directory = seeddesk_app_storage::test_support::Directory::new("settings-dictation-on");
        let off = || reply(false, serde_json::json!({ "state": "off" }));
        let on = || reply(true, serde_json::json!({ "state": "ready" }));
        let (mut page, asked) = desktop(vec![on(), on(), off(), off()]);
        page.models = Some(models(&directory));
        page.refresh();
        assert_eq!(
            row(&page.view(), REMOVE).label,
            "Turn off and delete the speech model"
        );
        press(&mut page, REMOVE);
        assert_eq!(asked.lock().unwrap()[2]["operation"], "remove");
        assert_eq!(page.refresh_within(), Some(Duration::from_secs(1)));
        assert!(!row(&page.view(), REMOVE).enabled);
        // The helper ended without deleting it.
        page.refresh();
        assert!(!directory.join("dictation").exists());
        assert_eq!(page.refresh_within(), None);
    }

    #[test]
    fn an_unanswered_look_keeps_what_the_desktop_last_said() {
        let downloading = serde_json::to_vec(&reply(
            true,
            serde_json::json!({ "state": "downloading", "done": 1_000_000, "total": 79_375_095 }),
        ))
        .unwrap();
        let (relay, _) = relay::queued(vec![
            Ok(downloading),
            Err(NoAnswer::Unreachable("reloading".into())),
        ]);
        let mut page = Dictation::with_relay(relay);
        page.refresh();
        page.refresh();
        let view = page.view();
        assert!(view.notice.is_some());
        assert!(row(&view, ON).enabled);
        assert_eq!(
            row(&view, ON).kind,
            seeddesk_control_ui::RowKind::Check(true)
        );
        assert!(row(&view, "dictation-how").label.contains("Super+H"));
        assert_eq!(
            page.refresh_within(),
            Some(Duration::from_secs(1)),
            "the download is still followed"
        );
    }

    #[test]
    fn the_download_line_stands_below_every_control_and_an_idle_page_asks_nothing() {
        for (enabled, state, shown, pace) in [
            (false, "off", false, None),
            (true, "ready", true, None),
            (true, "starting", true, Some(Duration::from_secs(1))),
        ] {
            let (mut page, _) =
                desktop(vec![reply(enabled, serde_json::json!({ "state": state }))]);
            page.refresh();
            let view = page.view();
            let last = view.rows.last().unwrap();
            assert_eq!(last.id == "dictation-state", shown, "{state}");
            assert_eq!(last.id == REFRESH, !shown, "{state}");
            assert_eq!(page.refresh_within(), pace, "{state}");
        }
    }

    #[test]
    fn choosing_a_language_or_model_sends_the_whole_choice() {
        let (mut page, asked) = desktop(vec![
            reply(true, serde_json::json!({ "state": "ready" })),
            reply(true, serde_json::json!({ "state": "ready" })),
            reply(true, serde_json::json!({ "state": "starting" })),
        ]);
        page.refresh();
        press(&mut page, &format!("{LANGUAGE}de"));
        press(&mut page, &format!("{MODEL}fast"));
        let asked = asked.lock().unwrap();
        assert_eq!(asked[1]["language"], "de");
        assert_eq!(asked[2]["model"], "fast");
        assert_eq!(asked[2]["enabled"], true);
    }

    #[test]
    fn a_failed_download_stands_in_the_notice_band_with_try_again() {
        let (mut page, asked) = desktop(vec![
            reply(
                true,
                serde_json::json!({ "state": "failed", "problem": "network" }),
            ),
            reply(true, serde_json::json!({ "state": "starting" })),
        ]);
        page.refresh();
        let view = page.view();
        assert_eq!(
            view.notice.as_deref(),
            Some("The speech model could not be downloaded. Check that this computer is online, then press Try again.")
        );
        assert!(row(&view, RETRY).enabled);
        assert!(row(&view, REMOVE).enabled);
        press(&mut page, RETRY);
        assert_eq!(asked.lock().unwrap()[1]["operation"], "retry");
        assert_eq!(page.view().notice, None);
    }

    #[test]
    fn the_keys_are_named_as_the_desktop_says_and_an_old_desktop_is_explained() {
        let (mut page, _) = desktop(vec![reply(true, serde_json::json!({ "state": "ready" }))]);
        page.refresh();
        assert_eq!(
            row(&page.view(), "dictation-how").label,
            "Hold Super+H, speak, and let go: what you said is typed where you are typing. Or press Super+Shift+H to start, and again to finish."
        );
        let (mut old, _) = desktop(vec![serde_json::json!({ "result": "something_else" })]);
        old.refresh();
        assert_eq!(
            old.view().notice.as_deref(),
            Some("This desktop does not offer dictation yet. Restart SeedDesk to use it.")
        );
    }

    /// Verifies accessibility/Point-at contract when reached via window search: the compositor
    /// accepts the window's whole inventory and each dropdown reports its shown answer.
    #[test]
    fn the_page_found_by_searching_describes_every_control_and_what_each_dropdown_shows() {
        use seeddesk_app_window::shell::test::CTRL;
        use smithay_client_toolkit::seat::keyboard::Keysym;

        let answer =
            serde_json::to_vec(&reply(false, serde_json::json!({ "state": "off" }))).unwrap();
        let mut window = crate::test_support::open_page_window(
            1200,
            800,
            crate::page::PageId::Dictation,
            Box::new(crate::form::FormPage::new(
                seeddesk_app_drawing::text::Text::new().unwrap(),
                "Dictation",
                Box::new(Dictation::with_relay(relay::static_reply(answer))),
                Box::new(|| {}),
            )),
            false,
        );
        window.chord(CTRL, Keysym::f);
        window.type_text("Dictation");
        let hit = crate::shell::search::Hit::Page(crate::page::PageId::Dictation);
        assert!(
            window.app().shell.hits.contains(&hit),
            "{:?}",
            window.app().shell.hits
        );
        let area = crate::shell::layout::area_of(
            &window.app().shell,
            crate::shell::layout::Target::Hit(hit),
        )
        .unwrap();
        window.click_in(area);
        assert_eq!(window.app().shell.selected, crate::page::PageId::Dictation);

        let inventory = crate::shell::inspect::inventory(&mut window.app_mut().shell, 512).unwrap();
        seeddesk_settings_ui::test_support::inspect::validate_inventory(&inventory);
        let nodes = inventory["nodes"].as_array().unwrap();
        assert_eq!(inventory["nodes_complete"], true);
        assert_eq!(inventory["nodes_total"], nodes.len());
        let node = |id: &str| {
            nodes
                .iter()
                .find(|node| node["control_id"] == id)
                .unwrap_or_else(|| panic!("{id} is in the inventory: {nodes:?}"))
        };
        assert_eq!(node("settings-window")["role"], "window");
        assert_eq!(node(ON)["role"], "checkbox");
        assert_eq!(node("dictation-language")["role"], "combobox");
        assert_eq!(
            node("dictation-language")["value"]["text"],
            "Recognize the language automatically"
        );
        assert_eq!(
            node("dictation-model")["value"]["text"],
            "Balanced: 79 MB download (recommended)"
        );
    }
}
