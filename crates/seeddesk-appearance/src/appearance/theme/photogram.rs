//! A contact print. Every coating specifies its own development curve and inks.
use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mask {
    Dragonfly,
    Fern,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Soft,
    Steep,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Photogram {
    pub mask: Mask,
    pub span_percent: u8,
    /// At full transmission this much exposure reaches half development.
    pub half_dose_ms: u16,
    pub response: Response,
    pub wash_ms: u16,
    pub paper: Color,
    pub emulsion: Color,
    pub stencil: Color,
    /// Increasing development, from the first traces to saturation.
    pub pigments: [Color; 3],
}

impl Photogram {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(32..=64).contains(&self.span_percent)
            || !(400..=6000).contains(&self.half_dose_ms)
            || !(600..=5000).contains(&self.wash_ms)
        {
            return Err("Set the stencil width to 32–64 percent, half exposure to 400–6000 milliseconds and wash to 600–5000 milliseconds.".into());
        }
        let mut tones = self.pigments.to_vec();
        tones.push(self.emulsion);
        if tones
            .iter()
            .enumerate()
            .any(|(i, tone)| tones[..i].contains(tone))
            || tones
                .iter()
                .chain([&self.paper, &self.stencil])
                .any(|c| c.alpha() != 255)
        {
            return Err("Use opaque colours for the print. Choose three different pigments, each distinct from the emulsion.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{named, Accent, Published, Theme};
    use serde_json::json;

    #[test]
    fn a_print_needs_a_complete_recipe_and_its_own_surface() {
        let mut theme = named("cyanotype").unwrap();
        for name in ["original", "vitrail"] {
            let mut other = named(name).unwrap();
            other.photogram = theme.photogram;
            assert!(other.validate().is_err());
        }
        let envelope = Published {
            theme: theme.clone(),
            accent: Accent::ORIGINAL,
        };
        let bytes = envelope.to_bytes().unwrap();
        for (key, value) in [
            ("mask", json!("image")),
            ("response", json!("linear")),
            ("span_percent", json!(31)),
            ("span_percent", json!(65)),
            ("half_dose_ms", json!(399)),
            ("half_dose_ms", json!(6001)),
            ("wash_ms", json!(599)),
            ("wash_ms", json!(5001)),
            ("paper", json!("#fffefc80")),
            ("stencil", json!(null)),
            ("emulsion", json!("#141618aa")),
            ("program", json!("")),
            ("pigments", json!(["#223344", "#223344", "#aabbcc"])),
            ("pigments", json!(["#223344", "#aabbcc"])),
        ] {
            let mut doc = serde_json::to_value(&theme).unwrap();
            doc["photogram"][key] = value;
            assert!(Theme::parse(&doc.to_string()).is_err(), "{key}");
            let mut file: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            file["theme"] = doc;
            assert!(
                Published::read(&serde_json::to_vec(&file).unwrap())
                    .unwrap()
                    .theme
                    .photogram
                    .is_none(),
                "{key}"
            );
        }
        let spec = theme.photogram.as_mut().unwrap();
        spec.mask = super::Mask::Fern;
        spec.span_percent = 32;
        spec.response = super::Response::Soft;
        spec.wash_ms = 600;
        spec.half_dose_ms = 6000;
        spec.pigments.reverse();
        let doc = serde_json::to_string(&theme).unwrap();
        assert_eq!(Theme::parse(&doc).unwrap(), theme);
        let published = Published {
            theme,
            accent: Accent::ORIGINAL,
        };
        assert_eq!(
            Published::read(&published.to_bytes().unwrap())
                .unwrap()
                .theme,
            published.theme
        );
    }
}
