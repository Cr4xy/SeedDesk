//! Coordinate translation shared by page composition and window inspection.
use serde_json::Value;
const SCENE: i64 = 1024;
pub fn translate_region(node: &mut Value, dx: i32, dy: i32) {
    let Some(spans) = node
        .get_mut("region")
        .and_then(|region| region.get_mut("spans"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for span in spans {
        let Some(rectangle) = span.get_mut("rectangle") else {
            continue;
        };
        for (key, by) in [("x", dx), ("y", dy)] {
            if let Some(value) = rectangle.get(key).and_then(Value::as_i64) {
                rectangle[key] = Value::from(value + i64::from(by) * SCENE);
            }
        }
    }
}
