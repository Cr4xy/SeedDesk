//! Dimension lines between visible window edges. All lettering, units and
//! equality decisions belong to the desktop.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Axes {
    Horizontal,
    Vertical,
    Both,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Dimensions {
    pub axes: Axes,
    /// Numeral height in logical pixels at normal text size.
    pub size: u8,
    /// Keep clear of other ink and the ends of the opposed edges.
    pub clearance: u8,
    /// Maximum number of labelled gaps per display.
    pub limit: u8,
}

impl Dimensions {
    pub fn validate(self) -> Result<(), String> {
        for (name, value, low, high) in [
            ("size", self.size, 14, 26),
            ("clearance", self.clearance, 4, 24),
            ("limit", self.limit, 1, 8),
        ] {
            if !(low..=high).contains(&value) {
                return Err(format!("Choose a dimensions {name} from {low} to {high}."));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{named, Published, Theme};
    use serde_json::json;

    #[test]
    fn dimensions_are_bounded_exclusive_and_never_inherited() {
        let mut published = Published::of(&Default::default());
        published.theme = named("drafting-room").unwrap();
        let bytes = published.to_bytes().unwrap();
        assert_eq!(Published::read(&bytes).unwrap(), published);
        let document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for (field, bad) in [
            ("size", json!(13)),
            ("size", json!(27)),
            ("clearance", json!(3)),
            ("clearance", json!(25)),
            ("limit", json!(0)),
            ("limit", json!(9)),
            ("limit", json!(1.5)),
            ("axes", json!("diagonal")),
            ("caption", json!("anything")),
            ("file", json!("anything")),
        ] {
            let mut copy = document.clone();
            copy["theme"]["dimensions"][field] = bad;
            assert!(Theme::parse(&copy["theme"].to_string()).is_err(), "{field}");
            let read = Published::read(&serde_json::to_vec(&copy).unwrap()).unwrap();
            assert_eq!(read.theme.dimensions, None);
        }
        let mut missing = document;
        missing["theme"]
            .as_object_mut()
            .unwrap()
            .remove("dimensions");
        let read = Published::read(&serde_json::to_vec(&missing).unwrap()).unwrap();
        assert_eq!(read.theme.dimensions, None);
        for name in [
            "original",
            "paper",
            "kohaku",
            "tidepool",
            "letterpress",
            "night-freight",
        ] {
            let mut copy = named(name).unwrap();
            copy.dimensions = published.theme.dimensions;
            assert!(copy.validate().is_err(), "{name}");
        }
    }
}
