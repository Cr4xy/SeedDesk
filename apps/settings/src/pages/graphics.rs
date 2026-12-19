//! Stores graphics adapter preference (Performance default vs least power) in
//! `seeddesk/graphics.json` in the config dir. The broker re-reads it on startup and GPU hotplug
//! and propagates the chosen adapter to subsequently started programs.

use std::path::PathBuf;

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

    /// The preference a saved document states; anything else is the default,
    /// exactly as the broker reads it.
    fn read(document: &str) -> Self {
        let chosen = serde_json::from_str::<serde_json::Value>(document)
            .ok()
            .and_then(|value| value.get("prefer")?.as_str().map(str::to_owned));
        match chosen.as_deref() {
            Some("power-saving") => Self::PowerSaving,
            _ => Self::Performance,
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
    prefer: Prefer,
    /// How many graphics adapters the kernel lists, which decides whether the
    /// choice can change anything at all.
    adapters: usize,
    error: Option<String>,
}

impl Graphics {
    pub fn new() -> Self {
        Self::at(location(), adapters("/sys/class/drm"))
    }

    fn at(path: Option<PathBuf>, adapters: usize) -> Self {
        let mut graphics = Self {
            path,
            prefer: Prefer::Performance,
            adapters,
            error: None,
        };
        graphics.load();
        graphics
    }

    fn load(&mut self) {
        self.prefer = self
            .path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map_or(Prefer::Performance, |document| Prefer::read(&document));
    }

    fn save(&mut self, prefer: Prefer) {
        let Some(path) = self.path.clone() else {
            self.error = Some(text("Settings cannot find your configuration folder.").to_owned());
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
                self.error = None;
            }
            Err(_) => {
                self.error = Some(text("The graphics preference could not be saved.").to_owned())
            }
        }
    }
}

impl Default for Graphics {
    fn default() -> Self {
        Self::new()
    }
}

/// The graphics cards the kernel lists below `drm`: `card0`, `card1`, never
/// their connectors such as `card0-DP-1`.
fn adapters(drm: &str) -> usize {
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
        if self.adapters < 2 {
            rows.push(Row::text(
                "single",
                text("This computer lists one graphics adapter, so this choice changes nothing here."),
            ));
        }
        View {
            title: crate::localization::text("Graphics").into(),
            rows,
            notice: self.error.clone(),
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
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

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

    #[test]
    fn the_fastest_adapter_is_the_default_and_a_choice_is_saved_for_the_broker() {
        let directory = Directory::new("graphics-preference");
        let path = directory.join("seeddesk/graphics.json");
        let mut graphics = Graphics::at(Some(path.clone()), 2);
        assert_eq!(chosen(&graphics), ["performance"]);

        choose(&mut graphics, "power-saving");
        assert_eq!(chosen(&graphics), ["power-saving"]);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(Prefer::read(&saved), Prefer::PowerSaving);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&saved).unwrap()["prefer"],
            "power-saving",
            "the broker reads exactly this key"
        );

        let reopened = Graphics::at(Some(path), 2);
        assert_eq!(chosen(&reopened), ["power-saving"]);
    }

    #[test]
    fn an_unreadable_preference_is_the_default() {
        assert_eq!(Prefer::read("{}"), Prefer::Performance);
        assert_eq!(Prefer::read("nonsense"), Prefer::Performance);
        assert_eq!(
            Prefer::read(r#"{"prefer": "power-saving"}"#),
            Prefer::PowerSaving
        );
    }

    #[test]
    fn cards_are_counted_and_their_connectors_are_not() {
        let directory = Directory::new("graphics-cards");
        for name in ["card0", "card1", "card0-DP-1", "renderD128", "version"] {
            std::fs::create_dir_all(directory.join(name)).unwrap();
        }
        assert_eq!(adapters(directory.path.to_str().unwrap()), 2);
        let single = Graphics::at(None, 1);
        assert!(single.view().rows.iter().any(|row| row.id == "single"));
    }
}
