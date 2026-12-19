//! Checks app-specific colour pairs via crate::theme::own_role under every shipped theme and
//! Original's mapped values (since SeedDesk's surface checker misses wrong role mappings that only
//! fail off Original), measuring through any screen effect at worst ratio. Asset-repo themes are
//! checked only under high contrast, leaving ordinary contrast to the theme.

use seeddesk_ui::appearance::effect::Reading;
use seeddesk_ui::appearance::theme::readability::{DISPLAY, MARK, TEXT};
use seeddesk_ui::appearance::theme::{self, Color, Published, Theme, ThemeName, SHIPPED};
use seeddesk_ui::appearance::{self, contrast_ratio, Accent, Snapshot};

/// The name Original's values are checked under when they are not Original:
/// every own colour then takes the shared role it stands for, read out of
/// Original's values, which is what a theme copied from Original draws.
pub const ORIGINAL_MAPPED: &str = "original-mapped";

#[track_caller]
pub fn assert_readable(declare: impl FnMut(&mut Reads)) {
    let found = shortfalls(declare);
    assert!(found.is_empty(), "{}", found.join("\n"));
}

#[must_use]
pub fn shortfalls(declare: impl FnMut(&mut Reads)) -> Vec<String> {
    shortfalls_under(themes(), declare)
}

/// Every shipped theme by its name, Original first, then Original's values
/// published as [`ORIGINAL_MAPPED`].
#[must_use]
pub fn themes() -> Vec<Snapshot> {
    use std::io::Read;
    let mut themes = shipped_themes();
    if let Some(path) = std::env::var_os("SEEDDESK_TEST_THEME_CANDIDATES") {
        let file =
            std::fs::File::open(path).expect("the explicit candidate theme snapshot is readable");
        let mut bytes = Vec::new();
        file.take(seeddesk_ui::appearance::theme::repository::MAX_CATALOGUE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .expect("read bounded candidate theme snapshot");
        themes.extend(
            candidate_themes(&bytes).expect("the explicit candidate theme snapshot is valid"),
        );
    }
    themes
}

fn candidate_themes(bytes: &[u8]) -> Result<Vec<Snapshot>, String> {
    use seeddesk_ui::appearance::theme::repository::{
        validate_theme, MAX_CATALOGUE_BYTES, MAX_THEMES,
    };
    use seeddesk_ui::appearance::theme::repository::{AvailableThemes, RepositoryThemes};
    if bytes.len() > MAX_CATALOGUE_BYTES {
        return Err("candidate theme snapshot exceeds its size limit".into());
    }
    let document: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let entries = document
        .get("themes")
        .and_then(serde_json::Value::as_array)
        .ok_or("candidate snapshot has no themes")?;
    if document.get("schema").and_then(serde_json::Value::as_u64) != Some(1)
        || entries.len() > MAX_THEMES
    {
        return Err("invalid candidate theme snapshot".into());
    }
    let mut valid = Vec::new();
    for entry in entries {
        let id = entry
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or("candidate theme has no identifier")?;
        let written = serde_json::to_string(&entry["theme"]).map_err(|error| error.to_string())?;
        if let Err(reason) = validate_theme(id, &written) {
            // Its own check-theme job rejects acceptance. Independent apps
            // still test every candidate that has drawable valid source.
            eprintln!("Theme candidate omitted ({id}): {reason}");
            continue;
        }
        valid.push(entry.clone());
    }
    let candidates = RepositoryThemes::read(
        &serde_json::to_vec(&serde_json::json!({"schema": 1, "themes": valid}))
            .map_err(|error| error.to_string())?,
    )?;
    let available = AvailableThemes::of(&candidates, None);
    let mut snapshots = Vec::new();
    for entry in available
        .themes
        .iter()
        .filter(|entry| entry.repository.is_some())
    {
        let mut snapshot = named(
            &entry.reference,
            Some((*entry.theme).clone().resolved(Accent::ORIGINAL)),
        );
        snapshot.preferences.high_contrast = true;
        snapshots.push(snapshot);
    }
    Ok(snapshots)
}

fn shipped_themes() -> Vec<Snapshot> {
    let mut themes = Vec::new();
    for shipped in SHIPPED {
        themes.push(named(shipped.name, None));
    }
    let mut mapped = Theme::original();
    ORIGINAL_MAPPED.clone_into(&mut mapped.name);
    themes.push(named(ORIGINAL_MAPPED, Some(mapped)));
    themes
}

fn named(name: &str, published: Option<Theme>) -> Snapshot {
    Snapshot {
        preferences: appearance::Preferences {
            theme: ThemeName::new(name).expect("a theme's name is a valid name"),
            ..appearance::Preferences::default()
        },
        theme: published.map(|theme| {
            std::sync::Arc::new(Published {
                accent: Accent::ORIGINAL,
                theme,
            })
        }),
        ..Snapshot::default()
    }
}

/// [`shortfalls`] under the appearances `themes` lists, each adopted on this
/// thread in turn while `declare` runs, and the appearance this thread had
/// before adopted again afterwards.
#[must_use]
pub fn shortfalls_under(
    themes: impl IntoIterator<Item = Snapshot>,
    mut declare: impl FnMut(&mut Reads),
) -> Vec<String> {
    struct Restore(Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(self.0.clone());
        }
    }
    let _restore = Restore(appearance::current());
    let mut found = Vec::new();
    for snapshot in themes {
        appearance::adopt(snapshot);
        let (name, effect) =
            theme::with(|theme| (theme.name.clone(), theme.effect.as_deref().map(Reading::of)));
        let mut reads = Reads {
            theme: name,
            effect,
            shortfalls: Vec::new(),
        };
        declare(&mut reads);
        found.append(&mut reads.shortfalls);
    }
    found
}

pub struct Reads {
    theme: String,
    effect: Option<Reading>,
    shortfalls: Vec<String>,
}

impl Reads {
    #[must_use]
    pub fn theme(&self) -> &str {
        &self.theme
    }

    pub fn text(&mut self, what: &str, ink: u32, ground: u32) {
        self.reaches(what, ink, ground, TEXT);
    }

    pub fn display(&mut self, what: &str, ink: u32, ground: u32) {
        self.reaches(what, ink, ground, DISPLAY);
    }

    pub fn mark(&mut self, what: &str, ink: u32, ground: u32) {
        self.reaches(what, ink, ground, MARK);
    }

    /// `ink` laid on `ground` reaching `need`, without and through the
    /// theme's effect. A see-through ink is measured laid over the ground; a
    /// see-through ground has to be laid over what it stands on first.
    pub fn reaches(&mut self, what: &str, ink: u32, ground: u32, need: f64) {
        let theme = &self.theme;
        let surface = Color::from_argb(ground);
        if surface.alpha() != u8::MAX {
            self.shortfalls.push(format!(
                "{theme}: {what}: the ground {ground:08x} is see-through; lay it over what it stands on first"
            ));
            return;
        }
        let surface = surface.rgb_channels();
        let drawn = Color::from_argb(ink).over(surface);
        let plain = contrast_ratio(drawn, surface);
        let through = self.effect.as_ref().map_or(plain, |effect| {
            plain.min(effect.worst_ratio(drawn, surface))
        });
        if through + 1e-9 < need {
            let effect = if through < plain {
                format!(" through its effect ({plain:.2}:1 without)")
            } else {
                String::new()
            };
            self.shortfalls.push(format!(
                "{theme}: {what}: {ink:08x} on {ground:08x} reads {through:.2}:1{effect} where it needs {need}:1"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::own_role;

    #[test]
    fn every_shipped_theme_and_original_mapped_are_checked_in_turn() {
        let mut checked = Vec::new();
        let mut drawn = Vec::new();
        let found = shortfalls_under(shipped_themes(), |reads| {
            checked.push(reads.theme().to_owned());
            drawn.push(own_role(0xff12_3456, |theme| {
                theme.palette.widgets.shared_tile
            }));
        });
        assert!(found.is_empty(), "{found:?}");
        let mut expected: Vec<String> = SHIPPED
            .iter()
            .map(|shipped| shipped.name.to_owned())
            .collect();
        expected.push(ORIGINAL_MAPPED.to_owned());
        assert_eq!(checked, expected);
        assert_eq!(drawn[0], 0xff12_3456, "Original draws the literal");
        assert_eq!(
            drawn[SHIPPED.len()],
            Theme::original().palette.widgets.shared_tile.argb(),
            "Original's values mapped draw the shared role"
        );
    }

    #[test]
    fn a_pair_is_named_under_each_theme_it_falls_short_in() {
        // The shared text reads on the shared background in every theme, and
        // the literal grey on it reads only under Original, whose background
        // is dark: under Original's values mapped it is the disabled text.
        let found = shortfalls(|reads| {
            reads.text(
                "words",
                crate::theme::role_text(),
                crate::theme::role_background(),
            );
            reads.text(
                "a hint",
                own_role(0xffadb2bd, |theme| {
                    theme.palette.widgets.shared_text_disabled
                }),
                crate::theme::role_background(),
            );
        });
        assert!(
            found.iter().all(|shortfall| shortfall.contains("a hint")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|shortfall| shortfall.starts_with(&format!("{ORIGINAL_MAPPED}: a hint: "))),
            "{found:?}"
        );
        assert!(
            !found
                .iter()
                .any(|shortfall| shortfall.starts_with("original: ")),
            "{found:?}"
        );
    }

    #[test]
    fn a_theme_s_effect_takes_a_pair_below_what_it_reads_without_one() {
        let scanlined = |strength: f64| {
            let mut theme = Theme::original();
            "scanlined".clone_into(&mut theme.name);
            theme.effect = Some(
                serde_json::from_value(serde_json::json!([{
                    "name": "scanlines",
                    "parameters": { "strength": strength, "period": 3, "speed": 0 }
                }]))
                .expect("a scanlines layer"),
            );
            named("scanlined", Some(theme))
        };
        // Dark words on a light violet, at 4.55:1 without an effect.
        let declare = |reads: &mut Reads| reads.text("a key's name", 0xff23_2731, 0xff9a_7fd8);
        assert!(shortfalls_under([scanlined(0.0)], declare).is_empty());
        let found = shortfalls_under([scanlined(0.08)], declare);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("scanlined: a key's name: ff232731 on ff9a7fd8 reads ")
                && found[0].contains(" through its effect (4.55:1 without)"),
            "{found:?}"
        );
    }

    #[test]
    fn a_see_through_ink_is_laid_over_its_ground_and_a_see_through_ground_is_refused() {
        let found = shortfalls_under([named("original", None)], |reads| {
            // White at a tenth over black reads about 1.2:1.
            reads.text("a wash", 0x1aff_ffff, 0xff00_0000);
            reads.text("on glass", 0xffff_ffff, 0x8000_0000);
        });
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].starts_with("original: a wash: "), "{found:?}");
        assert!(found[1].contains("see-through"), "{found:?}");
    }

    #[test]
    fn the_appearance_the_thread_had_is_adopted_again() {
        let mut before = Snapshot::default();
        before.preferences.high_contrast = true;
        appearance::adopt(before.clone());
        let _ = shortfalls(|_| {});
        assert_eq!(appearance::current(), before);
        appearance::adopt(Snapshot::default());
    }
    #[test]
    fn explicit_repository_candidates_are_checked_only_with_high_contrast() {
        use seeddesk_ui::appearance::theme::repository::{RepositoryTheme, RepositoryThemes};
        let mut theme = Theme::original();
        theme.name = "warm-paper".into();
        let catalogue = RepositoryThemes {
            schema: 1,
            themes: ["first", "second"]
                .into_iter()
                .map(|repository| RepositoryTheme {
                    request: None,
                    repository: repository.into(),
                    id: "warm-paper".into(),
                    commit: "a".repeat(40),
                    theme: theme.clone(),
                })
                .collect(),
        };
        let snapshots = candidate_themes(&catalogue.to_bytes().unwrap()).unwrap();
        assert_eq!(snapshots.len(), 2);
        assert_eq!(
            snapshots[0].preferences.theme.as_str(),
            "repository:first:warm-paper"
        );
        assert_eq!(
            snapshots[1].preferences.theme.as_str(),
            "repository:second:warm-paper"
        );
        assert!(snapshots
            .iter()
            .all(|snapshot| snapshot.preferences.high_contrast));
        assert!(candidate_themes(b"{}").is_err());
    }
}
