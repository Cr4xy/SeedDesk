//! Altitude bands for a chart of the built-in desktop. Zero is the coast.
use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Contours {
    /// Extra radius of each window's influence, in percent of the short side.
    pub reach: u8,
    /// Strength of the fixed displacement of the chart's coordinate grid.
    pub roughness: u8,
    pub deep: Color,
    pub ink: Color,
    pub coast: Color,
    pub bands: Vec<Band>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Band {
    /// Lower edge of the band.
    pub level: i16,
    pub fill: Color,
}

impl Contours {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(12..=48).contains(&self.reach) || self.roughness > 100 {
            return Err("Choose a contour reach from 12 to 48 and roughness from 0 to 100.".into());
        }
        if !(5..=10).contains(&self.bands.len())
            || self.bands.iter().any(|b| !(-48..=144).contains(&b.level))
            || self.bands.windows(2).any(|w| w[1].level - w[0].level < 6)
            || !self.bands[2..self.bands.len() - 2]
                .iter()
                .any(|b| b.level == 0)
        {
            return Err("Give 5 to 10 contour levels from −48 to 144, increasing by at least 6. Include zero and at least two levels on each side.".into());
        }
        if [self.deep, self.ink, self.coast]
            .into_iter()
            .chain(self.bands.iter().map(|b| b.fill))
            .any(|c| c.alpha() != 255)
        {
            return Err("Use opaque colours for the contour lines and bands.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{named, Published, Theme};
    use serde_json::json;

    #[test]
    fn only_complete_bounded_charts_survive_publication() {
        let mut published = Published::of(&Default::default());
        published.theme = named("archipelago").unwrap();
        let bytes = published.to_bytes().unwrap();
        assert_eq!(Published::read(&bytes).unwrap(), published);
        let document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let chart = &document["theme"]["contours"];
        let mut invalid = vec![json!({}), json!(false)];
        for (key, value) in [
            ("reach", json!(11)),
            ("reach", json!(49)),
            ("reach", json!(12.5)),
            ("roughness", json!(101)),
            ("roughness", json!(-1)),
            ("ink", json!("#55555599")),
            ("coast", json!("#55555500")),
            ("deep", json!("blue")),
            ("script", json!("input")),
            ("bands", json!([])),
        ] {
            let mut bad = chart.clone();
            bad[key] = value;
            invalid.push(bad);
        }
        for levels in [
            &[-48, -24, 0, 12][..],
            &[-49, -12, 0, 12, 24],
            &[-48, -24, 0, 12, 145],
            &[-12, -10, 0, 12, 24],
            &[-24, -12, 0, 12, 12],
            &[-24, -12, 0, 48, 12],
            &[-24, -12, 6, 12, 24],
            &[-24, 0, 12, 24, 48],
            &[-48, -36, -24, 0, 24],
            &[-48, -36, -24, -12, 0, 12, 24, 36, 48, 60, 72],
        ] {
            let mut bad = chart.clone();
            bad["bands"] = levels
                .iter()
                .map(|level| json!({"level":level,"fill":"#123456"}))
                .collect();
            invalid.push(bad);
        }
        for (key, value) in [
            ("fill", json!("#11223344")),
            ("level", json!(0.5)),
            ("tile", json!("file")),
        ] {
            let mut bad = chart.clone();
            bad["bands"][0][key] = value;
            invalid.push(bad);
        }
        for bad in invalid {
            let mut copy = document.clone();
            copy["theme"]["contours"] = bad;
            assert!(Theme::parse(&copy["theme"].to_string()).is_err());
            assert!(Published::read(&serde_json::to_vec(&copy).unwrap())
                .unwrap()
                .theme
                .contours
                .is_none());
        }
        let mut missing = document;
        missing["theme"].as_object_mut().unwrap().remove("contours");
        assert!(Published::read(&serde_json::to_vec(&missing).unwrap())
            .unwrap()
            .theme
            .contours
            .is_none());
        for other in ["original", "vitrail"] {
            let mut copy = named(other).unwrap();
            copy.contours.clone_from(&published.theme.contours);
            assert!(copy.validate().is_err());
        }
    }
}
