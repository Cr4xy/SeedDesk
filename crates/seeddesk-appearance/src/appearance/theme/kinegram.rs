//! A barrier print in the spare part of a server title bar. The unit of
//! interlacing is a corresponding vertex, so the aperture can reconstruct
//! edges before rasterisation, even where a paw moves many pixels per pose.

use super::Color;
use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

pub const WIDTH: u16 = 512;
pub const HEIGHT: u16 = 128;
pub const MAX_VERTICES: usize = 320;
const MAX_POSES: usize = 16;
type Point = [u16; 2];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kinegram {
    /// Logical pixels of horizontal travel between adjacent bands.
    pub pitch: u8,
    pub poses: u8,
    /// The first ink floods the paper.
    pub colours: [Color; 8],
    pub layers: Vec<Layer>,
}

/// A closed, even-odd polygon in each pose, in painter's order. A single
/// plate prints the same shape across every band.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub ink: u8,
    poses: Strips,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Strips {
    bands: usize,
    samples: Vec<Point>,
}

impl<'de> Deserialize<'de> for Strips {
    // Lay down one cell per vertex. A fixed slit reads the cell from
    // right to left as the print moves right, so reverse the plate order.
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Strips, D::Error> {
        let plates = Vec::<Vec<Point>>::deserialize(input)?;
        let vertices = plates.first().map_or(0, Vec::len);
        let bands = plates.len();
        if bands > MAX_POSES
            || !(3..=MAX_VERTICES).contains(&vertices)
            || plates.iter().any(|plate| {
                plate.len() != vertices || plate.iter().any(|&[x, y]| x > WIDTH || y > HEIGHT)
            })
        {
            return Err(D::Error::custom(
                "Match the vertices in every pose and keep the print inside 512 by 128.",
            ));
        }
        let mut samples = Vec::with_capacity(vertices * bands);
        for vertex in 0..vertices {
            samples.extend(plates.iter().rev().map(|plate| plate[vertex]));
        }
        Ok(Strips { bands, samples })
    }
}

impl Serialize for Strips {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        let plates = (0..self.bands)
            .rev()
            .map(|index| {
                self.samples[index..]
                    .iter()
                    .step_by(self.bands)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        plates.serialize(output)
    }
}

impl Kinegram {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(6..=32).contains(&self.pitch)
            || !(4..=MAX_POSES).contains(&usize::from(self.poses))
            || self.colours.iter().any(|colour| colour.alpha() != 255)
        {
            return Err(
                "Choose a pitch of 6 to 32, 4 to 16 poses and eight opaque print colours.".into(),
            );
        }
        let mut remaining = MAX_VERTICES;
        let mut moves = false;
        if self.layers.len() > 32 {
            return Err("Use at most 32 layers in a moving print.".into());
        }
        for layer in &self.layers {
            let bands = layer.poses.bands;
            if usize::from(layer.ink) >= self.colours.len()
                || !(bands == 1 || bands == usize::from(self.poses))
            {
                return Err(
                    "Choose an ink from 0 to 7 and draw one plate or all poses in each layer."
                        .into(),
                );
            }
            let mut cells = layer.poses.samples.chunks_exact(bands);
            remaining = remaining
                .checked_sub(cells.len())
                .ok_or("Use at most 320 vertices per pose across all layers.")?;
            moves |= cells.any(|cell| cell.iter().any(|&point| point != cell[0]));
        }
        if !moves {
            return Err("Draw at least two different poses in the moving print.".into());
        }
        Ok(())
    }
}

impl Layer {
    /// Integrate one pitch-wide aperture through each cell. Between two
    /// registrations it exposes fractions of two adjacent bands. Wrap at
    /// the cell boundary, including on displays left of the origin.
    pub fn read(&self, x: i32, pitch: u8) -> impl Iterator<Item = [f32; 2]> + '_ {
        let bands = self.poses.bands;
        let pitch = i32::from(pitch.max(1));
        let offset = x.rem_euclid(pitch * bands as i32);
        let right = bands - 1 - (offset / pitch) as usize;
        let left = (right + bands - 1) % bands;
        let mix = (offset % pitch) as f32 / pitch as f32;
        self.poses.samples.chunks_exact(bands).map(move |cell| {
            std::array::from_fn(|axis| {
                let a = f32::from(cell[right][axis]);
                a + (f32::from(cell[left][axis]) - a) * mix
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::appearance::{
        theme::{named, tests::mutate_published, Published, Theme},
        Accent,
    };
    use serde_json::json;

    #[test]
    fn moving_print_is_an_indivisible_bounded_declaration() {
        let theme = named("zoetrope").unwrap();
        let published = Published {
            theme,
            accent: Accent::ORIGINAL,
        };
        let reloaded = Published::read(&published.to_bytes().unwrap()).unwrap();
        assert_eq!(published, reloaded);
        let print = serde_json::to_value(&published.theme.kinegram).unwrap();
        let triangle = json!([[0, 0], [512, 128], [512, 0]]);
        let plate = json!({"ink": 2, "poses": [triangle]});
        // An animated control layer ensures the structural rejection
        // cases below cannot pass just because the plate never moves.
        let moving = print["layers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["poses"].as_array().unwrap().len() > 1)
            .unwrap();
        let mut overflowing = vec![plate.clone(); 32];
        overflowing.push(moving.clone());
        let mut mismatched = moving.clone();
        mismatched["poses"][1] = triangle.clone();
        for (key, bad) in [
            ("pitch", json!(5)),
            ("pitch", json!(33)),
            ("pitch", json!(7.1)),
            ("poses", json!(3)),
            ("poses", json!(17)),
            ("poses", json!(11)),
            ("script", json!("repeat")),
            ("image", json!("file")),
            ("text", json!("print")),
            ("colours", json!(vec!["#00000080"; 8])),
            ("layers", json!([])),
            ("layers", json!([plate])),
            ("layers", json!(overflowing)),
            (
                "layers",
                json!([moving, {"ink":1,"poses":[[[0,0],[0,1],[513,0]]]}]),
            ),
            (
                "layers",
                json!([moving, {"ink":1,"poses":[[[0,0],[0,1],[0,129]]]}]),
            ),
            (
                "layers",
                json!([moving, {"ink":1,"poses":[triangle,[[1,2],[3,4]]]}]),
            ),
            ("layers", json!([mismatched])),
            (
                "layers",
                json!([moving, {"ink":0,"poses":[vec![[0,0];321]]}]),
            ),
            (
                "layers",
                json!([moving, {"ink":0,"poses":[vec![[0,0];320]]}]),
            ),
            ("layers", json!([moving, {"ink":8,"poses":[triangle]}])),
            (
                "layers",
                json!([moving, {"ink":1,"poses":[triangle],"control":0}]),
            ),
        ] {
            let mut value = serde_json::to_value(&published.theme).unwrap();
            value["kinegram"][key] = bad;
            assert!(Theme::parse(&value.to_string()).is_err(), "{key}");
            let read = mutate_published(&published, |doc| doc["theme"] = value).unwrap();
            assert!(read.theme.kinegram.is_none(), "{key}");
        }
        let missing = mutate_published(&published, |doc| {
            doc["theme"].as_object_mut().unwrap().remove("kinegram");
        })
        .unwrap();
        assert!(missing.theme.kinegram.is_none());
        for name in ["original", "vitrail"] {
            let mut value = serde_json::to_value(named(name).unwrap()).unwrap();
            value["kinegram"] = print.clone();
            assert!(Theme::parse(&value.to_string()).is_err());
        }
    }

    #[test]
    fn a_turning_vane_reads_across_the_seam_and_in_reverse() {
        let mut theme = named("afterglow").unwrap();
        theme.kinegram = Some(serde_json::from_value(json!({
            "pitch":10,"poses":4,
            "colours":["#102e34","#fddda7","#bb5943","#f8ae34","#8fc6be","#ab3881","#266988","#f8eace"],
            "layers":[{"ink":3,"poses":[
                [[256,64],[226,4],[286,4]],
                [[256,64],[316,34],[316,94]],
                [[256,64],[286,124],[226,124]],
                [[256,64],[196,94],[196,34]]
            ]}]
        })).unwrap());
        let theme = Theme::parse(&serde_json::to_string(&theme).unwrap()).unwrap();
        let print = theme.kinegram.unwrap();
        let tip = |x| print.layers[0].read(x, print.pitch).nth(1).unwrap();
        assert_eq!(tip(0), [226., 4.]);
        assert_eq!(tip(10), [316., 34.]);
        assert_eq!(tip(-5), [211., 49.]);
        assert_eq!(tip(35), tip(-5));
        assert_eq!(tip(0), tip(40));
    }
}
