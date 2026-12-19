//! The dyes and proportions of a horizontal ribbon loom.
use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Material {
    Silk,
    Linen,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Braid {
    pub material: Material,
    /// Width of a ribbon and length of an exchange in design units.
    pub width: u8,
    pub pitch: u8,
    /// From left to right when the loom is threaded.
    pub dyes: [Color; 4],
    pub wood: Color,
    pub metal: Color,
}

impl Braid {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(14..=26).contains(&self.width) || !(72..=120).contains(&self.pitch) {
            return Err(
                "Choose a ribbon width from 14 to 26 and a crossing length from 72 to 120.".into(),
            );
        }
        if self
            .dyes
            .iter()
            .chain([&self.wood, &self.metal])
            .any(|c| c.alpha() != 255)
            || self
                .dyes
                .iter()
                .enumerate()
                .any(|(i, dye)| self.dyes[..i].contains(dye))
        {
            return Err("Choose four distinct ribbon dyes. Use opaque colours for the dyes, wood and metal.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{named, Accent, Published, Theme};
    use serde_json::json;

    #[test]
    fn only_complete_bounded_loom_settings_travel() {
        let theme = named("bobbin").unwrap();
        let mut published = Published {
            theme: theme.clone(),
            accent: Accent::ORIGINAL,
        };
        for name in ["original", "vitrail"] {
            let mut other = named(name).unwrap();
            other.braid = theme.braid;
            assert!(other.validate().is_err());
        }
        for (key, value) in [
            ("material", json!("script")),
            ("speed", json!(1)),
            ("width", json!(13)),
            ("width", json!(27)),
            ("pitch", json!(71)),
            ("pitch", json!(121)),
            ("pitch", json!(93.2)),
            ("wood", json!("#841030ef")),
            ("dyes", json!(["#ddccbb", "#ddccbb", "#ddcc00", "#00ccbb"])),
            ("dyes", json!(["#ffffff"])),
        ] {
            let mut doc = serde_json::to_value(&theme).unwrap();
            doc["braid"][key] = value;
            assert!(Theme::parse(&doc.to_string()).is_err(), "{key}");
            let mut file: serde_json::Value =
                serde_json::from_slice(&published.to_bytes().unwrap()).unwrap();
            file["theme"] = doc;
            let read = Published::read(&serde_json::to_vec(&file).unwrap()).unwrap();
            assert!(read.theme.braid.is_none(), "{key}");
        }
        let spec = published.theme.braid.as_mut().unwrap();
        spec.material = super::Material::Linen;
        spec.pitch = 72;
        spec.width = 14;
        spec.dyes.reverse();
        assert_eq!(
            Published::read(&published.to_bytes().unwrap())
                .unwrap()
                .theme,
            published.theme
        );
    }
}
