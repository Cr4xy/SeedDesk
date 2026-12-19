//! A finite charge of three minerals. The desktop owns the mechanics,
//! the glass and the collision grid. Only proportions and colours are data.

use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Granular {
    /// Horizontal position in thousandths of the work area.
    pub source: u16,
    /// Grain width in logical pixels before fitting the grid.
    pub pitch: u8,
    /// Grains per mineral, in order, and number of repetitions.
    pub strata: [u16; 3],
    pub cycles: u8,
    /// Maximum grains per second.
    pub rate: u16,
    /// Acceleration in 1/256 cell per five-millisecond step squared.
    pub gravity: u8,
    /// Low or high resting friction for each mineral.
    pub friction: [u8; 3],
    /// Glass shadow, reflected light and the three minerals.
    pub colours: [Color; 5],
}

impl Granular {
    pub fn charge(self) -> usize {
        self.strata.into_iter().map(usize::from).sum::<usize>() * usize::from(self.cycles)
    }

    pub(super) fn validate(self) -> Result<(), String> {
        if !(150..=850).contains(&self.source) || !(4..=8).contains(&self.pitch) {
            return Err(
                "Choose a sand source 150–850 thousandths across and a grain width of 4–8 pixels."
                    .into(),
            );
        }
        if self.strata.iter().any(|n| !(40..=1200).contains(n))
            || !(1..=4).contains(&self.cycles)
            || self.charge() > 3600
        {
            return Err(
                "Choose 40–1200 grains per layer and 1–4 cycles, up to 3600 grains in total."
                    .into(),
            );
        }
        if !(60..=400).contains(&self.rate)
            || !(4..=24).contains(&self.gravity)
            || self.friction.iter().any(|f| !(1..=2).contains(f))
        {
            return Err(
                "Choose 60–400 grains per second, gravity 4–24 and friction 1 or 2 for each layer."
                    .into(),
            );
        }
        if self.colours.iter().any(|c| c.alpha() != 255) {
            return Err("Choose five opaque colours for the glass and sand.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{named, tests::mutate_published, Published, Theme};
    use crate::appearance::Accent;
    use serde_json::json;

    #[test]
    fn finite_strata_are_exclusive_and_read_only_as_a_complete_specification() {
        let published = Published {
            theme: named("hourglass").unwrap(),
            accent: Accent::ORIGINAL,
        };
        let spec = published.theme.granular.unwrap();
        assert_eq!(spec.charge(), 2280);
        for name in ["original", "vitrail"] {
            let mut other = named(name).unwrap();
            other.granular = Some(spec);
            assert!(Theme::parse(&serde_json::to_string(&other).unwrap()).is_err());
        }
        let mut other = published.theme.clone();
        let bed = other.granular.as_mut().unwrap();
        bed.strata = [40, 1160, 600];
        bed.source = 850;
        bed.pitch = 4;
        bed.friction = [1, 2, 1];
        assert_eq!(
            Theme::parse(&serde_json::to_string(&other).unwrap()).unwrap(),
            other
        );
        for (key, bad) in [
            ("rate", json!(401)),
            ("rate", json!(59)),
            ("rate", json!(80.5)),
            ("pitch", json!(9)),
            ("pitch", json!(3)),
            ("source", json!(851)),
            ("source", json!(149)),
            ("gravity", json!(25)),
            ("gravity", json!(3)),
            ("friction", json!([2, 0, 2])),
            ("friction", json!([3, 1, 1])),
            ("cycles", json!(0)),
            ("cycles", json!(4)),
            ("cycles", json!(5)),
            ("strata", json!([40, 40])),
            ("strata", json!([1201, 45, 40])),
            ("strata", json!([39, 55, 60])),
            ("colours", json!(vec!["#ffffff80"; 5])),
            ("program", json!("code")),
        ] {
            let mut value = serde_json::to_value(&published.theme).unwrap();
            value["granular"][key] = bad;
            assert!(Theme::parse(&value.to_string()).is_err(), "{key}");
            let read = mutate_published(&published, |doc| doc["theme"] = value).unwrap();
            assert!(read.theme.granular.is_none(), "{key}");
        }
        let read = mutate_published(&published, |doc| {
            doc["theme"]["granular"]
                .as_object_mut()
                .unwrap()
                .remove("gravity");
        })
        .unwrap();
        assert!(read.theme.granular.is_none());
    }
}
