//! Magnetic poles on opposite margins of each ordinary window.
use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// North on the right of wide or square frames and the left of tall ones.
    Aspect,
    /// North on the right regardless of aspect.
    East,
    /// North at the bottom regardless of aspect.
    South,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Magnetism {
    pub axis: Axis,
    /// Softening length of the poles in logical pixels.
    pub core: u8,
    /// Field strength in percent.
    pub strength: u8,
    /// Separation of the filings and length of each needle arm in design pixels.
    pub pitch: u8,
    pub needle: u8,
    /// Pivot centres as percentages of output width and height.
    pub probes: Vec<[u8; 2]>,
    pub glass: Color,
    pub iron: Color,
    pub filament: Color,
    pub brass: Color,
    pub north: Color,
    pub south: Color,
}

impl Magnetism {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(8..=48).contains(&self.core) || !(25..=200).contains(&self.strength) {
            return Err("Use a magnetic core from 8 to 48 and strength from 25 to 200.".into());
        }
        if !(10..=24).contains(&self.pitch) || !(16..=40).contains(&self.needle) {
            return Err(
                "Use a filing pitch from 10 to 24 and a needle radius from 16 to 40.".into(),
            );
        }
        if !(1..=9).contains(&self.probes.len())
            || self.probes.iter().enumerate().any(|(i, p)| {
                self.probes[..i].contains(p) || p.iter().any(|n| !(5..=95).contains(n))
            })
        {
            return Err("Place 1 to 9 magnetic probes at different positions, each coordinate from 5 to 95 percent.".into());
        }
        if [
            self.glass,
            self.iron,
            self.filament,
            self.brass,
            self.north,
            self.south,
        ]
        .iter()
        .any(|c| c.alpha() != 255)
            || self.north == self.south
        {
            return Err("Use opaque materials and different colours for the two poles.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{named, Published, Theme};
    use serde_json::json;

    #[test]
    fn only_complete_bounded_magnetic_recipes_survive_publication() {
        let mut published = Published::of(&Default::default());
        published.theme = named("lodestone").unwrap();
        let bytes = published.to_bytes().unwrap();
        assert_eq!(Published::read(&bytes).unwrap(), published);
        let mut document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let spec = document["theme"]["magnetism"].take();
        let reject = |bad| {
            let mut copy = document.clone();
            copy["theme"]["magnetism"] = bad;
            assert!(Theme::parse(&copy["theme"].to_string()).is_err());
            assert!(Published::read(&serde_json::to_vec(&copy).unwrap())
                .unwrap()
                .theme
                .magnetism
                .is_none());
        };
        for (name, value) in [
            ("axis", json!("title")),
            ("core", json!(7)),
            ("core", json!(49)),
            ("strength", json!(24)),
            ("strength", json!(201)),
            ("pitch", json!(9)),
            ("pitch", json!(25)),
            ("pitch", json!(11.1)),
            ("needle", json!(15)),
            ("needle", json!(41)),
            ("source", json!("pointer")),
            ("probes", json!([])),
            ("probes", json!([[4, 50]])),
            ("probes", json!([[5, 96]])),
            ("probes", json!([[50, 50], [50, 50]])),
            ("probes", json!([[40, 40, 40]])),
            (
                "probes",
                json!((5..15).map(|x| [x, 10]).collect::<Vec<_>>()),
            ),
            ("iron", json!("#fafafa90")),
            ("south", spec["north"].clone()),
        ] {
            let mut changed = spec.clone();
            changed[name] = value;
            reject(changed);
        }
        for key in spec.as_object().unwrap().keys() {
            let mut partial = spec.clone();
            partial.as_object_mut().unwrap().remove(key);
            reject(partial);
        }
        document["theme"]
            .as_object_mut()
            .unwrap()
            .remove("magnetism");
        assert!(Published::read(&serde_json::to_vec(&document).unwrap())
            .unwrap()
            .theme
            .magnetism
            .is_none());
        for name in ["original", "vitrail"] {
            let mut other = named(name).unwrap();
            other.magnetism.clone_from(&published.theme.magnetism);
            assert!(other.validate().is_err());
        }
    }
}
