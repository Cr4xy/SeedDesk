//! Business adapter to the existing generic Settings form. A later dedicated
//! painter can use Worker, presentation::view/action without rewriting policy.
use super::{locale, model::Action as TabletAction, presentation, worker::Worker};
use seeddesk_app_services::regional::{self, Language};
use seeddesk_control_ui::{Action, Model, UnsavedForm, View};

/// The press that saves every tablet's unapplied numbers before the window
/// closes. No row shows it: the close question presses it.
const SAVE_DRAFTS: &str = "tablet-save-drafts";

#[derive(Default)]
pub struct Settings {
    pub worker: Worker,
    validation: Option<&'static str>,
    /// Each tablet's number fields as last typed and not yet applied, so a
    /// draft stays with its own tablet while another one is shown.
    drafts: presentation::Drafts,
}
/// The window's own language. The form shows the page again in a new one
/// without asking the desktop for anything.
fn language() -> Language {
    regional::preferences().language
}
impl Settings {
    /// An explicit isolated model for application-level fixtures. The callback
    /// travels with the form actor; no thread-local or native relay is needed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn controlled(
        relay: impl Fn(&[u8]) -> Result<Vec<u8>, seeddesk_app_services::desktop_service::NoAnswer>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            worker: Worker::with_relay(relay),
            ..Self::default()
        }
    }
    fn draft(&mut self, id: &str, value: &str) {
        if let Some((device, name)) = presentation::number_of(id) {
            self.drafts.insert((device, name), value.to_owned());
        }
    }
    /// Remember a field a press carried only when it says something other
    /// than what the page showed for it, so untouched numbers never count
    /// as unsaved.
    fn snapshot(&mut self, id: &str, value: &str) {
        let Some((device, name)) = presentation::number_of(id) else {
            return;
        };
        let key = (device, name);
        let shown = self
            .worker
            .model
            .inventory
            .devices
            .iter()
            .find(|entry| entry.device == device)
            .and_then(|entry| {
                presentation::current_numbers(entry)
                    .into_iter()
                    .find(|(known, _)| *known == name)
            })
            .map(|(_, value)| value);
        if self.drafts.contains_key(&key) || value.trim().parse().ok() != shown {
            self.drafts.insert(key, value.to_owned());
        }
    }
    /// Save every tablet's drafts, one tablet after another, each to its own
    /// tablet. The first that cannot be saved stops the rest and keeps its
    /// drafts, with the page's notice or check saying why.
    fn save_drafts(&mut self) {
        let devices: std::collections::BTreeSet<u64> =
            self.drafts.keys().map(|(device, _)| *device).collect();
        for device in devices {
            let Some(entry) = self
                .worker
                .model
                .inventory
                .devices
                .iter()
                .find(|entry| entry.device == device)
            else {
                self.validation = Some("removed");
                return;
            };
            let changes = match presentation::draft_changes(entry, &self.drafts) {
                Ok(changes) => changes,
                Err(key) => {
                    self.validation = Some(key);
                    return;
                }
            };
            if changes.is_empty() {
                continue;
            }
            if !self.worker.save_draft(device, changes) {
                return;
            }
            self.forget_reached_drafts();
            if self.drafts.keys().any(|(owner, _)| *owner == device) {
                return;
            }
        }
    }
    /// A draft the tablet now has, after its Apply or by any other way, is
    /// no longer a draft.
    fn forget_reached_drafts(&mut self) {
        for device in &self.worker.model.inventory.devices {
            for (name, value) in presentation::current_numbers(device) {
                let key = (device.device, name);
                if self
                    .drafts
                    .get(&key)
                    .is_some_and(|text| text.trim().parse() == Ok(value))
                {
                    self.drafts.remove(&key);
                }
            }
        }
    }
}
impl Model for Settings {
    fn view(&self) -> View {
        let mut view = presentation::view(&self.worker.model, language(), &self.drafts);
        if let Some(key) = self.validation {
            view.notice = Some(locale::text(language(), key).into());
        }
        view
    }
    fn action(&mut self, action: Action) {
        let (id, fields) = match action {
            Action::Edit { id, value } => {
                self.draft(&id, &value);
                return;
            }
            Action::Activate { id, fields } => (id, fields),
        };
        // Every press carries the shown tablet's settled fields: before a
        // Select shows another tablet, they are this one's drafts.
        for (field, value) in &fields {
            self.snapshot(field, value);
        }
        self.validation = None;
        if id == SAVE_DRAFTS {
            self.save_drafts();
            return;
        }
        match presentation::action(&id, &fields) {
            Ok(action) => self.worker.dispatch(action),
            Err(key) => self.validation = Some(key),
        }
        self.forget_reached_drafts();
    }
    fn unsaved(&self) -> Option<UnsavedForm> {
        (!self.drafts.is_empty()).then(|| UnsavedForm {
            what: locale::text(language(), "unsaved_what").into(),
            save: SAVE_DRAFTS.into(),
        })
    }
    fn refresh(&mut self) {
        self.worker.dispatch(TabletAction::Refresh);
        self.forget_reached_drafts();
    }
    /// Nothing here changes on its own often enough to ask the desktop again
    /// and again: the page reads when it opens, after each change, and when
    /// Refresh is pressed.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_settings_ui::test_support::{
        form_helpers::{edit, press, press_with},
        with_language,
    };
    #[test]
    fn form_adapter_uses_prepared_actions_and_preserves_ids_across_languages() {
        let mut settings = Settings::default();
        settings.worker.model.inventory = two_tablets();
        settings.worker.model.selected = Some(7);
        let shown = |language| with_language(language, || settings.view());
        let (english, german) = (shown(Language::English), shown(Language::German));
        assert_eq!(german.title, "Stift & Grafiktablett");
        let ids = |view: &View| -> Vec<_> {
            view.rows
                .iter()
                .map(|row| (row.id.clone(), row.action_id.clone()))
                .collect()
        };
        assert_eq!(ids(&english), ids(&german));
        press(&mut settings, "tablet:0:7:area");
        assert_eq!(settings.validation, Some("area_error"));
        assert!(!settings.worker.model.busy());
    }
    fn two_tablets() -> super::super::service::Inventory {
        use super::super::service::{Area, Device, Inventory, Pressure, Settings as Values};
        let values = Values {
            active_area: Some(Area {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            }),
            pressure_curve: Some(Pressure { gamma: 1.0 }),
            ..Values::default()
        };
        let tablet = |device, name: &str| Device {
            device,
            name: name.into(),
            size_mm: None,
            association: "connection".into(),
            defaults: values.clone(),
            current: values.clone(),
            configured: Values::default(),
            problem: None,
            problem_code: None,
        };
        Inventory {
            serial: 3,
            devices: vec![tablet(7, "Tablet A"), tablet(8, "Tablet B")],
            ..Inventory::default()
        }
    }
    fn number(view: &View, id: &str) -> Option<i64> {
        view.rows
            .iter()
            .find(|row| row.id == id)
            .and_then(|row| match row.kind {
                seeddesk_control_ui::RowKind::Number(number) => Some(number.value),
                _ => None,
            })
    }

    #[test]
    fn a_number_typed_for_one_tablet_stays_with_it_and_never_reaches_another() {
        let mut settings = Settings::default();
        settings.worker.model.inventory = two_tablets();
        settings.worker.model.selected = Some(7);
        assert_eq!(number(&settings.view(), "tablet-7-pressure"), Some(100));
        edit(&mut settings, "tablet-7-pressure", "200");
        let typed: std::collections::BTreeMap<String, String> =
            [("tablet-7-pressure".into(), "200".into())].into();
        press_with(
            &mut settings,
            "tablet-select-8",
            &[("tablet-7-pressure", "200")],
        );
        assert_eq!(settings.worker.model.selected, Some(8));
        let view = settings.view();
        assert_eq!(number(&view, "tablet-8-pressure"), Some(100));
        assert_eq!(number(&view, "tablet-7-pressure"), None);
        let apply = view
            .rows
            .iter()
            .find(|row| row.id == "tablet-apply-pressure")
            .and_then(|row| row.action_id.clone())
            .unwrap();
        assert_eq!(
            presentation::action(&apply, &typed),
            Err("pressure_error"),
            "the other tablet's Apply finds none of its own fields in A's"
        );

        press_with(
            &mut settings,
            "tablet-select-7",
            &[("tablet-8-pressure", "100")],
        );
        assert_eq!(number(&settings.view(), "tablet-7-pressure"), Some(200));
        assert_eq!(number(&settings.view(), "tablet-8-pressure"), None);

        settings.worker.model.inventory.devices[0]
            .current
            .pressure_curve = Some(super::super::service::Pressure { gamma: 2.0 });
        settings.forget_reached_drafts();
        assert!(settings.drafts.is_empty(), "applied, it is no draft");
    }

    /// A draft for a tablet not shown makes the page unsaved; saving it on
    /// the way out writes it to that tablet alone, without changing which
    /// tablet is shown, and answers only once the write is done.
    #[test]
    fn closing_saves_a_hidden_tablets_draft_to_that_tablet() {
        use super::super::service::{Outcome, Pressure, Reply, Request, VERSION};
        use std::sync::{Arc, Mutex};
        let written = Arc::new(Mutex::new(Vec::new()));
        let inventory = Arc::new(Mutex::new(two_tablets()));
        let (seen, state) = (written.clone(), inventory.clone());
        let mut settings = Settings {
            worker: super::super::worker::Worker::with_relay(move |body| {
                let request: Request = serde_json::from_slice(body).unwrap();
                let mut inventory = state.lock().unwrap();
                if let Request::Set {
                    device, settings, ..
                } = &request
                {
                    let entry = inventory
                        .devices
                        .iter_mut()
                        .find(|entry| entry.device == *device)
                        .unwrap();
                    entry.current.pressure_curve = settings.pressure_curve;
                    entry.configured = settings.clone();
                    inventory.outcome = Some(Outcome::Applied);
                    inventory.serial += 1;
                }
                seen.lock().unwrap().push(request);
                Ok(serde_json::to_vec(&Reply::Devices {
                    version: VERSION,
                    inventory: inventory.clone(),
                })
                .unwrap())
            }),
            ..Settings::default()
        };
        settings.worker.model.inventory = two_tablets();
        settings.worker.model.selected = Some(8);
        assert!(settings.unsaved().is_none());
        edit(&mut settings, "tablet-7-pressure", "200");
        let unsaved = settings.unsaved().expect("A's draft is unsaved");
        assert_eq!(unsaved.save, SAVE_DRAFTS);
        press_with(&mut settings, SAVE_DRAFTS, &[("tablet-8-pressure", "100")]);
        let written = written.lock().unwrap();
        assert!(matches!(
            written.as_slice(),
            [Request::Set { device: 7, settings: values, .. }]
                if values.pressure_curve == Some(Pressure { gamma: 2.0 })
        ));
        assert_eq!(settings.worker.model.selected, Some(8), "B stays shown");
        assert!(settings.unsaved().is_none(), "the untouched B adds nothing");
        assert!(!settings.worker.model.busy());
    }

    /// A draft no Apply would take is not written on the way out: it stays,
    /// and the page says why, so the window stays open.
    #[test]
    fn a_draft_out_of_range_is_kept_and_explained_on_the_way_out() {
        let mut settings = Settings::default();
        settings.worker.model.inventory = two_tablets();
        settings.worker.model.selected = Some(8);
        edit(&mut settings, "tablet-7-pressure", "5");
        press(&mut settings, SAVE_DRAFTS);
        assert_eq!(settings.validation, Some("pressure_error"));
        assert!(settings.unsaved().is_some());
        assert!(!settings.worker.model.busy());
    }

    /// One query as the page opens, and none while it stands idle: the form
    /// sets no timer for it, and neither a view nor another language asks.
    #[test]
    fn an_idle_page_asks_the_desktop_nothing() {
        use super::super::service::{Reply, VERSION};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let asked = Arc::new(AtomicUsize::new(0));
        let seen = asked.clone();
        let mut settings = Settings::controlled(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::to_vec(&Reply::Devices {
                version: VERSION,
                inventory: two_tablets(),
            })
            .unwrap())
        });
        settings.refresh();
        let view = settings.view();
        assert_eq!(view.notice, None, "reading is no failure");
        assert!(view.rows.iter().any(|row| row.id == "tablet-device-7"));
        with_language(Language::German, || settings.view());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(settings.refresh_within(), None);
        press(&mut settings, "tablet-refresh");
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }
}
