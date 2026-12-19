//! One cast. A smaller formation uses the beginning of the same drawing,
//! so put its most characteristic points first.

use super::Color;
use serde::{de::SeqAccess, Deserialize, Deserializer, Serialize};

pub const MAX_BIRDS: usize = 224;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flock {
    /// Isotropic coordinates in a square of side 1000. The first bird
    /// wears the contrasting plumage throughout every flight.
    #[serde(deserialize_with = "points")]
    pub formation: Vec<[u16; 2]>,
    /// Lower edge of the nesting area, in thousandths of work height.
    pub sky: u16,
    /// Maximum flight time after the final assignment.
    pub duration_ms: u16,
    /// Zenith, afterlight, sun, water, shore, ink and traveller.
    pub colours: [Color; 7],
}

fn points<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<[u16; 2]>, D::Error> {
    struct Points;

    impl<'de> serde::de::Visitor<'de> for Points {
        type Value = Vec<[u16; 2]>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "an array of up to {MAX_BIRDS} pairs of coordinates")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut points = Vec::with_capacity(MAX_BIRDS);
            while let Some(point) = seq.next_element()? {
                if points.len() == MAX_BIRDS {
                    return Err(serde::de::Error::invalid_length(MAX_BIRDS + 1, &self));
                }
                points.push(point);
            }
            Ok(points)
        }
    }

    input.deserialize_seq(Points)
}

impl Flock {
    pub(super) fn validate(&self) -> Result<(), String> {
        let mut points = self.formation.clone();
        points.sort_unstable();
        if !(64..=MAX_BIRDS).contains(&points.len())
            || points.iter().flatten().any(|&p| p > 1000)
            || points.windows(2).any(|pair| pair[0] == pair[1])
            || (0..2).any(|axis| {
                let values = points.iter().map(|p| p[axis]);
                values.clone().max().unwrap() - values.min().unwrap() < 100
            })
        {
            return Err(format!("Give the flock 64–{MAX_BIRDS} distinct points within 0–1000 spanning at least 100 on each axis."));
        }
        if !(550..=850).contains(&self.sky)
            || !(900..=3600).contains(&self.duration_ms)
            || self.colours.iter().any(|c| c.alpha() != 255)
        {
            return Err("Choose a sky depth of 550–850 thousandths, a flight of 900–3600 milliseconds and seven opaque colours.".into());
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
    fn only_complete_bounded_formations_stand_alone_or_reach_publication() {
        let source = Published {
            theme: named("murmuration").unwrap(),
            accent: Accent::ORIGINAL,
        };
        for name in ["original", "vitrail", "hourglass", "paper", "kohaku"] {
            let mut other = named(name).unwrap();
            other.flock.clone_from(&source.theme.flock);
            assert!(Theme::parse(&serde_json::to_string(&other).unwrap()).is_err());
        }
        let points = &source.theme.flock.as_ref().unwrap().formation;
        let mut outside = points.clone();
        outside[2][0] = 1001;
        let mut duplicate = points.clone();
        duplicate[3] = duplicate[0];
        for (key, value) in [
            ("formation", json!(outside)),
            ("formation", json!(duplicate)),
            ("formation", json!(&points[..63])),
            ("formation", json!(vec![[0, 1]; super::MAX_BIRDS + 1])),
            ("sky", json!(549)),
            ("sky", json!(851)),
            ("duration_ms", json!(899)),
            ("duration_ms", json!(3601)),
            ("duration_ms", json!(1100.1)),
            ("colours", json!(vec!["#112233cc"; 7])),
            ("program", json!("move")),
        ] {
            let mut doc = serde_json::to_value(&source.theme).unwrap();
            doc["flock"][key] = value;
            assert!(Theme::parse(&doc.to_string()).is_err(), "{key}");
            let read = mutate_published(&source, |v| v["theme"] = doc).unwrap();
            assert!(read.theme.flock.is_none(), "{key}");
        }
        let read = mutate_published(&source, |v| {
            v["theme"]["flock"].as_object_mut().unwrap().remove("sky");
        })
        .unwrap();
        assert!(read.theme.flock.is_none());
    }
}
