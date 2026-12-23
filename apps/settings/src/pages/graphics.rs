//! Stores graphics adapter preference (Performance default vs least power) in
//! `seeddesk/graphics.json` in the config dir. The broker re-reads it on startup and GPU hotplug
//! and propagates the chosen adapter to subsequently started programs.

use std::path::{Path, PathBuf};

use seeddesk_app_storage::homes::Home;
use seeddesk_control_ui::{Action, Model, Row, View};

use crate::service_locale::text;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Prefer {
    #[default]
    Performance,
    PowerSaving,
}

impl Prefer {
    fn word(self) -> &'static str {
        match self {
            Self::Performance => "performance",
            Self::PowerSaving => "power-saving",
        }
    }

    /// The preference a saved document states, the default where it states
    /// none, or nothing when it cannot be made out.
    fn read(document: &str) -> Option<Self> {
        let document = serde_json::from_str::<serde_json::Value>(document).ok()?;
        match document.as_object()?.get("prefer") {
            None => Some(Self::default()),
            Some(chosen) => match chosen.as_str()? {
                "performance" => Some(Self::Performance),
                "power-saving" => Some(Self::PowerSaving),
                _ => None,
            },
        }
    }
}

fn location() -> Option<PathBuf> {
    Home::Config
        .of_session()
        .map(|directory| directory.join("seeddesk/graphics.json"))
}

pub struct Graphics {
    path: Option<PathBuf>,
    /// Where the kernel lists its graphics adapters.
    drm: PathBuf,
    prefer: Prefer,
    /// Whether a preference is saved that cannot be made out. The broker then
    /// draws with the fastest adapter, which is what the page shows.
    unreadable: bool,
    /// How many graphics adapters the kernel lists, which decides whether the
    /// choice can change anything at all.
    adapters: usize,
    /// Why the last choice was not saved, until the next one.
    unsaved: Option<&'static str>,
}

impl Graphics {
    pub fn new() -> Self {
        Self::at(location(), PathBuf::from("/sys/class/drm"))
    }

    fn at(path: Option<PathBuf>, drm: PathBuf) -> Self {
        let mut graphics = Self {
            path,
            drm,
            prefer: Prefer::Performance,
            unreadable: false,
            adapters: 0,
            unsaved: None,
        };
        graphics.load();
        graphics
    }

    fn load(&mut self) {
        self.adapters = adapters(&self.drm);
        let saved = match self.path.as_ref().map(std::fs::read_to_string) {
            Some(Ok(document)) => Prefer::read(&document),
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => None,
            _ => Some(Prefer::default()),
        };
        self.unreadable = saved.is_none();
        self.prefer = saved.unwrap_or_default();
    }

    fn save(&mut self, prefer: Prefer) {
        let Some(path) = self.path.clone() else {
            self.unsaved = Some("Settings cannot find your configuration folder.");
            return;
        };
        let body = format!("{{\"prefer\": \"{}\"}}\n", prefer.word());
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| seeddesk_atomic_file::write(&path, body.as_bytes()));
        match written {
            Ok(()) => {
                self.prefer = prefer;
                self.unreadable = false;
                self.unsaved = None;
            }
            Err(_) => self.unsaved = Some("The graphics preference could not be saved."),
        }
    }

    fn notice(&self) -> Option<String> {
        let unread = self.unreadable.then_some(
            "The saved graphics preference could not be read, so SeedDesk uses the fastest adapter. Choose an adapter to save it again.",
        );
        let notices: Vec<_> = self.unsaved.into_iter().chain(unread).map(text).collect();
        (!notices.is_empty()).then(|| notices.join("\n"))
    }
}

impl Default for Graphics {
    fn default() -> Self {
        Self::new()
    }
}

/// The graphics cards the kernel lists below `drm`: `card0`, `card1`, never
/// their connectors such as `card0-DP-1`.
fn adapters(drm: &Path) -> usize {
    std::fs::read_dir(drm).map_or(0, |entries| {
        entries
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_prefix("card"))
                    .is_some_and(|number| {
                        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                    })
            })
            .count()
    })
}

impl Model for Graphics {
    fn view(&self) -> View {
        let mut rows = vec![
            Row::text(
                "about",
                text("On a computer with two graphics adapters, SeedDesk draws with the faster one. Drawing with the integrated one instead lets the other rest, which saves battery."),
            ),
            Row::choice(
                "performance",
                text("Fastest adapter (recommended)"),
                self.prefer == Prefer::Performance,
                self.path.is_some(),
            ),
            Row::choice(
                "power-saving",
                text("Power-saving adapter"),
                self.prefer == Prefer::PowerSaving,
                self.path.is_some(),
            ),
            Row::text(
                "when",
                text("SeedDesk applies a change the next time it starts. Programs opened after that use the same adapter."),
            ),
            Row::text(
                "outputs",
                text("On many laptops the HDMI and USB-C display ports are wired to the faster adapter. While a display is connected there, that adapter stays on to drive it."),
            ),
        ];
        match self.adapters {
            0 => rows.push(Row::text(
                "none",
                text("SeedDesk found no graphics adapter on this computer, so this choice changes nothing here."),
            )),
            1 => rows.push(Row::text(
                "single",
                text("This computer lists one graphics adapter, so this choice changes nothing here."),
            )),
            _ => {}
        }
        View {
            title: crate::localization::text("Graphics").into(),
            rows,
            notice: self.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        match id.as_str() {
            "performance" => self.save(Prefer::Performance),
            "power-saving" => self.save(Prefer::PowerSaving),
            _ => {}
        }
    }

    fn refresh(&mut self) {
        self.load();
    }

    fn followed(&self) -> Vec<PathBuf> {
        self.path.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use seeddesk_app_storage::test_support::Directory;
    use seeddesk_control_ui::{Action, Model};

    use super::{adapters, Graphics, Prefer};

    fn choose(graphics: &mut Graphics, id: &str) {
        graphics.action(Action::Activate {
            id: id.to_owned(),
            fields: BTreeMap::new(),
        });
    }

    fn chosen(graphics: &Graphics) -> Vec<String> {
        graphics
            .view()
            .rows
            .into_iter()
            .filter(|row| matches!(row.kind, seeddesk_control_ui::RowKind::Choice(true)))
            .map(|row| row.id)
            .collect()
    }

    /// A folder listing `count` adapters, as the kernel does, and the place of
    /// a preference beside it.
    fn computer(name: &str, count: usize) -> (Directory, PathBuf, PathBuf) {
        let directory = Directory::new(name);
        let drm = directory.join("drm");
        std::fs::create_dir_all(&drm).unwrap();
        for index in 0..count {
            std::fs::create_dir(drm.join(format!("card{index}"))).unwrap();
        }
        let path = directory.join("seeddesk/graphics.json");
        (directory, drm, path)
    }

    fn says(graphics: &Graphics, id: &str) -> bool {
        graphics.view().rows.iter().any(|row| row.id == id)
    }

    #[test]
    fn the_fastest_adapter_is_the_default_and_a_choice_is_saved_for_the_broker() {
        let (_directory, drm, path) = computer("graphics-preference", 2);
        let mut graphics = Graphics::at(Some(path.clone()), drm.clone());
        assert_eq!(chosen(&graphics), ["performance"]);
        assert_eq!(graphics.view().notice, None, "nothing saved is no fault");

        choose(&mut graphics, "power-saving");
        assert_eq!(chosen(&graphics), ["power-saving"]);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(Prefer::read(&saved), Some(Prefer::PowerSaving));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&saved).unwrap()["prefer"],
            "power-saving",
            "the broker reads exactly this key"
        );

        let reopened = Graphics::at(Some(path.clone()), drm);
        assert_eq!(chosen(&reopened), ["power-saving"]);
        assert_eq!(reopened.followed(), [path]);
    }

    #[test]
    fn a_preference_that_cannot_be_made_out_is_said_and_a_choice_replaces_it() {
        assert_eq!(Prefer::read("{}"), Some(Prefer::Performance));
        let (_directory, drm, path) = computer("graphics-unreadable", 2);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for document in [
            b"nonsense".as_slice(),
            b"[]",
            br#"{"prefer": "fastest"}"#,
            br#"{"prefer": 1}"#,
            b"\xff",
        ] {
            seeddesk_atomic_file::write(&path, document).unwrap();
            let mut graphics = Graphics::at(Some(path.clone()), drm.clone());
            assert_eq!(chosen(&graphics), ["performance"], "as the broker draws");
            let notice = graphics.view().notice.expect("the fault is said");
            assert!(notice.contains("could not be read"), "{notice}");
            choose(&mut graphics, "performance");
            assert_eq!(graphics.view().notice, None);
            graphics.refresh();
            assert_eq!(graphics.view().notice, None);
        }
    }

    #[test]
    fn a_choice_that_was_not_saved_is_said_until_the_next_one() {
        let (directory, drm, path) = computer("graphics-unsaved", 2);
        // Something stands where the preference's folder belongs.
        seeddesk_atomic_file::write(directory.join("seeddesk"), b"").unwrap();
        let mut graphics = Graphics::at(Some(path), drm);
        choose(&mut graphics, "power-saving");
        let said = |graphics: &Graphics| {
            graphics
                .view()
                .notice
                .is_some_and(|notice| notice.contains("could not be saved"))
        };
        assert!(said(&graphics));
        graphics.refresh();
        assert!(said(&graphics), "reading again does not take it away");
        std::fs::remove_file(directory.join("seeddesk")).unwrap();
        choose(&mut graphics, "power-saving");
        assert_eq!(graphics.view().notice, None);
    }

    #[test]
    fn cards_are_counted_again_on_every_reading_and_their_connectors_are_not() {
        let (_directory, drm, _) = computer("graphics-cards", 0);
        let mut graphics = Graphics::at(None, drm.clone());
        assert!(says(&graphics, "none") && !says(&graphics, "single"));
        for name in ["card0", "card0-DP-1", "renderD128", "version"] {
            std::fs::create_dir(drm.join(name)).unwrap();
        }
        assert_eq!(adapters(&drm), 1);
        graphics.refresh();
        assert!(says(&graphics, "single") && !says(&graphics, "none"));
        std::fs::create_dir(drm.join("card1")).unwrap();
        graphics.refresh();
        assert!(!says(&graphics, "single") && !says(&graphics, "none"));
    }
}
