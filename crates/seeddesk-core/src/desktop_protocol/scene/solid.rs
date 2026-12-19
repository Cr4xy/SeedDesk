use super::*;

/// Wire-packed as `PackedSceneElement` tuple array to avoid megabytes of repeated JSON field names
/// per frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "PackedSceneElement", into = "PackedSceneElement")]
pub struct SolidSceneElement {
    /// The element's box in [scene units](SCENE_UNITS_PER_PIXEL).
    pub rectangle: SceneRect,
    pub rgba: [u8; 4],
    /// Shell UI element: on Chrome and Modal planes, suppresses client pointer focus inside its
    /// bounds.
    /// On Inspection plane, client keeps motion/hover while buttons and axes route only to
    /// generation policy and never activate the client.
    pub pointer_opaque: bool,
}

/// Checks that `rgba` is premultiplied (R, G, B <= A); super-luminous channels add light on blend
/// and exceed 1.0 when decoded to linear light.
#[must_use]
pub const fn is_premultiplied(rgba: [u8; 4]) -> bool {
    let [red, green, blue, alpha] = rgba;
    red <= alpha && green <= alpha && blue <= alpha
}

/// Wire representation of [`SolidSceneElement`] as a fixed-length JSON array; serde rejects wrong
/// element counts just as `deny_unknown_fields` rejects unknown named fields.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct PackedSceneElement(i32, i32, i32, i32, u8, u8, u8, u8, bool);

impl From<PackedSceneElement> for SolidSceneElement {
    fn from(packed: PackedSceneElement) -> Self {
        let PackedSceneElement(x, y, width, height, red, green, blue, alpha, pointer_opaque) =
            packed;
        Self {
            rectangle: SceneRect {
                x,
                y,
                width,
                height,
            },
            rgba: [red, green, blue, alpha],
            pointer_opaque,
        }
    }
}

impl From<SolidSceneElement> for PackedSceneElement {
    fn from(element: SolidSceneElement) -> Self {
        Self(
            element.rectangle.x,
            element.rectangle.y,
            element.rectangle.width,
            element.rectangle.height,
            element.rgba[0],
            element.rgba[1],
            element.rgba[2],
            element.rgba[3],
            element.pointer_opaque,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Compositions carry tens of thousands of elements as packed JSON arrays; verifies every field
    /// round-trips and wrong-arity arrays are rejected.
    #[test]
    fn a_scene_element_survives_its_packed_wire_form() {
        let element = SolidSceneElement {
            rectangle: SceneRect {
                x: -2_147_483_648,
                y: 2_147_483_647,
                width: 1,
                height: 262_144,
            },
            rgba: [0, 128, 254, 255],
            pointer_opaque: true,
        };
        let encoded = serde_json::to_string(&element).expect("an element encodes");
        assert_eq!(
            encoded, "[-2147483648,2147483647,1,262144,0,128,254,255,true]",
            "an element travels as its values alone, in the order it declares them"
        );
        assert_eq!(
            serde_json::from_str::<SolidSceneElement>(&encoded).expect("it decodes"),
            element
        );
        // The whole composition it belongs to, so the field that repeats is
        // checked the way it is really sent.
        let scene = vec![element.clone(), element];
        assert_eq!(
            serde_json::from_str::<Vec<SolidSceneElement>>(
                &serde_json::to_string(&scene).expect("a composition encodes")
            )
            .expect("it decodes"),
            scene
        );
        for malformed in [
            "[1,2,3,4,5,6,7,255]",
            "[1,2,3,4,5,6,7,255,true,0]",
            "{\"rectangle\":{\"x\":1,\"y\":2,\"width\":3,\"height\":4},\
             \"rgba\":[5,6,7,255],\"pointer_opaque\":false}",
        ] {
            assert!(
                serde_json::from_str::<SolidSceneElement>(malformed).is_err(),
                "an element that is not exactly its own values must be refused: {malformed}"
            );
        }
    }
}
