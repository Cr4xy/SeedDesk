//! A cabinet cut on a square grid. The design describes the stock and
//! how to choose between neighbours. Only the desktop sees the holes.

use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inlay {
    /// Minimum side of a square in logical pixels.
    pub cut: u16,
    pub prefer: Preference,
    pub motif: Motif,
    /// Recess, three veneers from dark to light, metal and pearl.
    pub materials: [Color; 6],
    /// Time per exchange. Long paths share a fixed time budget.
    pub step_ms: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preference {
    Rows,
    Columns,
    Basket,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Motif {
    Compass,
    Ribbon,
}

impl Inlay {
    pub(super) fn validate(self) -> Result<(), String> {
        if !(64..=180).contains(&self.cut) {
            return Err("Choose an inlay cut between 64 and 180 pixels.".into());
        }
        if !(100..=420).contains(&self.step_ms) {
            return Err("Choose 100 to 420 milliseconds for each inlay movement.".into());
        }
        if self.materials.iter().any(|c| c.alpha() != 255) {
            return Err("Choose six opaque colours for the inlay.".into());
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
    fn accept_only_whole_bounded_inlays_on_their_own() {
        let published = Published {
            theme: named("marquetry").unwrap(),
            accent: Accent::ORIGINAL,
        };
        for name in ["original", "vitrail", "paper"] {
            let mut other = named(name).unwrap();
            other.inlay = published.theme.inlay;
            assert!(Theme::parse(&serde_json::to_string(&other).unwrap()).is_err());
        }
        for (key, bad) in [
            ("cut", json!(63)),
            ("cut", json!(181)),
            ("cut", json!(112.5)),
            ("step_ms", json!(99)),
            ("step_ms", json!(421)),
            ("step_ms", json!(-1)),
            ("prefer", json!("diagonals")),
            ("motif", json!("program")),
            ("materials", json!(vec!["#000000"; 5])),
            ("materials", json!(vec!["#fffffffe"; 6])),
            ("script", json!(true)),
        ] {
            let mut value = serde_json::to_value(&published.theme).unwrap();
            value["inlay"][key] = bad;
            assert!(Theme::parse(&value.to_string()).is_err(), "{key}");
            let read = mutate_published(&published, |doc| doc["theme"] = value).unwrap();
            assert!(read.theme.inlay.is_none(), "{key}");
        }
        let read = mutate_published(&published, |doc| {
            doc["theme"]["inlay"].as_object_mut().unwrap().remove("cut");
        })
        .unwrap();
        assert!(read.theme.inlay.is_none());
        let mut other = serde_json::to_value(&published.theme).unwrap();
        other["inlay"] = json!({
            "cut": 64, "prefer":"basket", "motif":"ribbon", "step_ms":100,
            "materials": ["#112733","#1e4756","#277b89","#72c5b9","#c3f9ed","#ff8051"]
        });
        let theme = Theme::parse(&other.to_string()).unwrap();
        assert_eq!(serde_json::to_value(theme.inlay).unwrap(), other["inlay"]);
    }
}
