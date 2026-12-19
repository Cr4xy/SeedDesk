//! A host-set page which reflows around ordinary windows. The theme
//! chooses an edition and its measure. It supplies no words or markup.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Edition {
    NightFerry,
    Orchard,
}

/// All distances are logical pixels at normal text size.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FlowPrint {
    pub edition: Edition,
    pub size: u8,
    /// Extra space between lines, in addition to the type size.
    pub leading: u8,
    /// Space reserved beside another column and around a window.
    pub gutter: u8,
    /// Longest allowed line before a column splits.
    pub measure: u16,
    pub illuminated: bool,
}

impl FlowPrint {
    pub fn validate(self) -> Result<(), String> {
        for (field, value, low, high) in [
            ("size", u16::from(self.size), 16, 28),
            ("leading", u16::from(self.leading), 8, 18),
            ("gutter", u16::from(self.gutter), 12, 48),
            ("measure", self.measure, 360, 720),
        ] {
            if !(low..=high).contains(&value) {
                return Err(format!("Choose a flow_print {field} from {low} to {high}."));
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
    fn a_page_accepts_only_known_editions_and_bounded_type() {
        let theme = named("letterpress").unwrap();
        let source = serde_json::to_value(&theme).unwrap();
        let mut published = Published::of(&Default::default());
        published.theme = theme;
        let document: serde_json::Value =
            serde_json::from_slice(&published.to_bytes().unwrap()).unwrap();
        assert_eq!(
            Published::read(&published.to_bytes().unwrap()).unwrap(),
            published
        );
        for (key, bad) in [
            ("text", json!("a caption")),
            ("command", json!("anything")),
            ("edition", json!("unknown")),
            ("leading", json!(7)),
            ("leading", json!(19)),
            ("gutter", json!(11)),
            ("gutter", json!(49)),
            ("measure", json!(359)),
            ("measure", json!(721)),
            ("size", json!(15)),
            ("size", json!(29)),
            ("size", json!(18.5)),
        ] {
            let mut copy = source.clone();
            copy["flow_print"][key] = bad;
            assert!(Theme::parse(&copy.to_string()).is_err(), "{key}");
            let mut wire = document.clone();
            wire["theme"] = copy;
            assert_eq!(
                Published::read(&serde_json::to_vec(&wire).unwrap())
                    .unwrap()
                    .theme
                    .flow_print,
                None
            );
        }
        for other in ["kohaku", "paper", "original", "tidepool"] {
            let mut copy = named(other).unwrap();
            copy.flow_print = published.theme.flow_print;
            assert!(copy.validate().is_err(), "{other}");
        }
        let mut absent = document;
        absent["theme"]
            .as_object_mut()
            .unwrap()
            .remove("flow_print");
        assert_eq!(
            Published::read(&serde_json::to_vec(&absent).unwrap())
                .unwrap()
                .theme
                .flow_print,
            None
        );
    }
}
