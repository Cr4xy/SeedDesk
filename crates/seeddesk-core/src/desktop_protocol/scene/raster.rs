use super::*;

use crate::desktop_protocol::catalog::{deserialize_base64_arc_bytes, serialize_base64_arc_bytes};

/// Maximum raster placements per composition; each placement is a pre-rasterized drawing rather
/// than a coverage run.
/// Bounds validation, ordering, and texture-cache work while accommodating labels and icons across
/// multiple displays.
pub const MAX_RASTER_SCENE_ELEMENTS: usize = 1024;
/// Per-image RGBA raster limits; per-image and aggregate bounds cap texture uploads on the renderer
/// that also drives scanout.
/// An unchanged immutable allocation is validated only once.
pub const MAX_RASTER_IMAGE_EXTENT: u32 = 8192;
pub const MAX_RASTER_IMAGE_PIXELS: usize = 16 * 1024 * 1024;
pub const MAX_RASTER_IMAGE_BYTES: usize = MAX_RASTER_IMAGE_PIXELS * 4;
/// Maximum decoded raster bytes across visible, capture, and shared background scenes so base64
/// (+1/3) fits in [`MAX_PROTOCOL_MESSAGE_BYTES`] beside solid scenes and desktop state.
/// Kept independent of the single-image limit so high-DPI shell labels/icons and captures do not
/// exhaust it and fall back to thousands of coverage runs.
pub const MAX_DESKTOP_RASTER_BYTES: usize = 4 * MAX_RASTER_IMAGE_BYTES;
const RASTER_IMAGE_HASH_DOMAIN: &[u8] = b"seeddesk-raster-image-v1\0";
/// Top-to-bottom premultiplied RGBA; id is raster_image_identity(w, h, pixels).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RasterImage {
    pub id: String,
    pub width: u32,
    pub height: u32,
    #[serde(
        serialize_with = "serialize_base64_arc_bytes",
        deserialize_with = "deserialize_base64_arc_bytes"
    )]
    pub pixels: Arc<[u8]>,
}

impl RasterImage {
    /// Named reference to pixels already held by the peer, avoiding ~30 MiB base64 resends when
    /// lock-screen keystrokes shift `solid_elements_before` and defeat splicing.
    /// [`resolve_held_raster_images`] substitutes the peer's allocation before validation so all
    /// pixel/size rules still apply; unknown IDs are refused so the next response resends pixels.
    #[must_use]
    pub fn held(id: String, width: u32, height: u32) -> Self {
        Self {
            id,
            width,
            height,
            pixels: Arc::from([] as [u8; 0]),
        }
    }

    /// Whether this is a peer-held reference rather than inline pixels; an empty `pixels` payload
    /// is unambiguous because every valid raster is at least 1x1.
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.pixels.is_empty()
    }
}

impl std::fmt::Debug for RasterImage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RasterImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.pixels.len())
            .field("held", &self.is_held())
            .finish()
    }
}

/// Replaces named images in `lists` with matching allocations in `holding` across all three peer
/// compositions (e.g. a lock screen referencing the desktop background photo).
/// Refuses unknown identities rather than substituting another image to prevent identity/pixel
/// mismatches.
pub(in crate::desktop_protocol) fn resolve_held_raster_images(
    lists: [&mut Vec<RasterSceneElement>; 3],
    holding: [&[RasterSceneElement]; 3],
) -> Result<()> {
    if lists
        .iter()
        .all(|list| list.iter().all(|element| !element.image.is_held()))
    {
        return Ok(());
    }
    let mut held: BTreeMap<&str, &Arc<RasterImage>> = BTreeMap::new();
    for list in holding {
        for element in list {
            if !element.image.is_held() {
                held.entry(element.image.id.as_str())
                    .or_insert(&element.image);
            }
        }
    }
    for list in lists {
        for element in list.iter_mut() {
            if !element.image.is_held() {
                continue;
            }
            let Some(image) = held.get(element.image.id.as_str()) else {
                bail!(
                    "desktop migration named a raster image the broker is not holding, {}x{}",
                    element.image.width,
                    element.image.height
                );
            };
            element.image = Arc::clone(image);
        }
    }
    Ok(())
}

#[must_use]
pub fn raster_image_identity(width: u32, height: u32, pixels: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(RASTER_IMAGE_HASH_DOMAIN);
    digest.update(width.to_le_bytes());
    digest.update(height.to_le_bytes());
    digest.update(pixels);
    crate::digest::hex(digest.finalize())
}

/// Immutable raster placement interleaved into solid painter's order via `solid_elements_before`
/// (ties keep list order), letting glyphs avoid hundreds of coverage runs.
/// `rectangle` normally maps 1:1 to `image.width` x `image.height` device pixels, except scaled-up
/// whole-display fallback textures and resampled scaled captures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RasterSceneElement {
    pub solid_elements_before: u32,
    pub rectangle: SceneRect,
    pub image: Arc<RasterImage>,
    pub pointer_opaque: bool,
}
pub(in crate::desktop_protocol) fn validate_raster_elements(
    name: &str,
    layer: CompositionLayer,
    solid_count: usize,
    rasters: &[RasterSceneElement],
    outputs: &[Rect],
    displays: &[DesktopDisplay],
) -> Result<()> {
    if rasters.len() > MAX_RASTER_SCENE_ELEMENTS {
        bail!(
            "desktop migration produced {} raster placements in the {name}, above the \
             {MAX_RASTER_SCENE_ELEMENTS} one composition may hold",
            rasters.len()
        );
    }
    if outputs.is_empty() && !rasters.is_empty() {
        bail!("desktop migration produced raster placements in the {name} with no output to draw them");
    }
    let mut prior_solids = 0_u32;
    for (index, element) in rasters.iter().enumerate() {
        let before = usize::try_from(element.solid_elements_before).unwrap_or(usize::MAX);
        if before > solid_count || (index > 0 && element.solid_elements_before < prior_solids) {
            bail!(
                "desktop migration placed raster {index} of {} in the {name} after {} solid \
                 elements, but the composition holds {solid_count} and raster insertion indexes \
                 must be ordered",
                rasters.len(),
                element.solid_elements_before
            );
        }
        prior_solids = element.solid_elements_before;
        validate_raster_image(name, index, &element.image)?;
        let Some((output_index, output)) = outputs
            .iter()
            .copied()
            .enumerate()
            .find(|(_, output)| element.rectangle.fits(*output))
        else {
            bail!(
                "desktop migration produced raster {index} of {} outside every output in the \
                 {name}, {}x{} at ({}, {}) scene units",
                rasters.len(),
                element.rectangle.width,
                element.rectangle.height,
                element.rectangle.x,
                element.rectangle.y
            );
        };
        let scale_percent = displays
            .get(output_index)
            .map_or(MIN_DISPLAY_SCALE_PERCENT, |display| display.scale_percent);
        let origin_x = i64::from(output.x) * i64::from(SCENE_UNITS_PER_PIXEL);
        let origin_y = i64::from(output.y) * i64::from(SCENE_UNITS_PER_PIXEL);
        let left = scene_device_pixel(i64::from(element.rectangle.x) - origin_x, scale_percent);
        let top = scene_device_pixel(i64::from(element.rectangle.y) - origin_y, scale_percent);
        let right =
            scene_device_pixel(element.rectangle.right() - origin_x, scale_percent).max(left + 1);
        let bottom =
            scene_device_pixel(element.rectangle.bottom() - origin_y, scale_percent).max(top + 1);
        let device_width = u32::try_from(right - left).unwrap_or(u32::MAX);
        let device_height = u32::try_from(bottom - top).unwrap_or(u32::MAX);
        if device_width != element.image.width || device_height != element.image.height {
            // Allow one scaled background underlay per output so evolving backgrounds avoid
            // full-res uploads.
            if layer == CompositionLayer::Background
                && !element.pointer_opaque
                && before == solid_count
                && element.rectangle == SceneRect::from_logical(output)
                && element.image.width <= device_width.min(256)
                && element.image.height <= device_height.min(256)
                && device_width.max(device_height) <= MAX_RASTER_IMAGE_EXTENT
                && u64::from(device_width) * u64::from(device_height)
                    <= MAX_RASTER_IMAGE_PIXELS as u64
                && !rasters[index + 1..]
                    .iter()
                    .any(|later| later.rectangle.intersects(output))
            {
                continue;
            }
            bail!(
                "desktop migration placed raster {index} of {} in the {name} as \
                 {device_width}x{device_height} device pixels at {scale_percent}%, but its image \
                 is {}x{}; a display raster must be placed at its native device size",
                rasters.len(),
                element.image.width,
                element.image.height
            );
        }
    }
    Ok(())
}

fn validate_raster_image(name: &str, index: usize, image: &Arc<RasterImage>) -> Result<()> {
    // Weak cache avoids retaining released textures and forces re-validation on new allocations
    // claiming the same id.
    thread_local! {
        static VERIFIED: std::cell::RefCell<Vec<std::sync::Weak<RasterImage>>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    if VERIFIED.with(|held| {
        held.borrow()
            .iter()
            .any(|entry| entry.as_ptr() == Arc::as_ptr(image) && entry.strong_count() > 0)
    }) {
        return Ok(());
    }
    if image.width == 0
        || image.height == 0
        || image.width > MAX_RASTER_IMAGE_EXTENT
        || image.height > MAX_RASTER_IMAGE_EXTENT
    {
        bail!(
            "desktop migration supplied raster {index} in the {name} with invalid image size \
             {}x{}; each side must be within 1..={MAX_RASTER_IMAGE_EXTENT}",
            image.width,
            image.height
        );
    }
    let pixels = usize::try_from(image.width)
        .ok()
        .and_then(|width| {
            usize::try_from(image.height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .unwrap_or(usize::MAX);
    if pixels > MAX_RASTER_IMAGE_PIXELS {
        bail!(
            "desktop migration supplied raster {index} in the {name} with {pixels} pixels, above \
             the {MAX_RASTER_IMAGE_PIXELS} one image may hold"
        );
    }
    let expected = pixels.saturating_mul(4);
    if expected > MAX_RASTER_IMAGE_BYTES || image.pixels.len() != expected {
        bail!(
            "desktop migration supplied raster {index} in the {name} as {}x{} RGBA pixels but \
             carried {} bytes instead of {expected}",
            image.width,
            image.height,
            image.pixels.len()
        );
    }
    if image.id.len() != 64
        || !image
            .id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || image.id != raster_image_identity(image.width, image.height, &image.pixels)
    {
        bail!("desktop migration supplied raster {index} in the {name} under the wrong content identity");
    }
    let mut visible = false;
    for pixel in image.pixels.as_chunks::<4>().0 {
        let alpha = pixel[3];
        visible |= alpha != 0;
        if !is_premultiplied(*pixel) {
            bail!(
                "desktop migration supplied raster {index} in the {name} with a color channel \
                 greater than alpha; raster pixels must be premultiplied RGBA"
            );
        }
    }
    if !visible {
        bail!("desktop migration supplied an entirely transparent raster at index {index} in the {name}");
    }
    VERIFIED.with(|held| {
        let mut held = held.borrow_mut();
        held.retain(|entry| entry.strong_count() > 0);
        if held.len() >= MAX_RASTER_SCENE_ELEMENTS * 3 {
            held.remove(0);
        }
        held.push(Arc::downgrade(image));
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;
    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn tile() -> SolidSceneElement {
        SolidSceneElement {
            rectangle: SceneRect::from_logical(rect(0, 0, 20, 20)),
            rgba: [20, 30, 40, 255],
            pointer_opaque: true,
        }
    }

    fn raster_image(width: u32, height: u32, pixels: &[[u8; 4]]) -> Arc<RasterImage> {
        let pixels = Arc::<[u8]>::from(pixels.iter().flatten().copied().collect::<Vec<_>>());
        Arc::new(RasterImage {
            id: raster_image_identity(width, height, &pixels),
            width,
            height,
            pixels,
        })
    }

    fn placed_image(
        rectangle: Rect,
        solid_elements_before: u32,
        image: Arc<RasterImage>,
    ) -> RasterSceneElement {
        RasterSceneElement {
            solid_elements_before,
            rectangle: SceneRect::from_logical(rectangle),
            image,
            pointer_opaque: false,
        }
    }

    fn raster_element(
        rectangle: Rect,
        solid_elements_before: u32,
        pixels: &[[u8; 4]],
    ) -> RasterSceneElement {
        placed_image(
            rectangle,
            solid_elements_before,
            raster_image(rectangle.width as u32, rectangle.height as u32, pixels),
        )
    }

    fn held_image(rectangle: Rect, id: String, width: u32, height: u32) -> RasterSceneElement {
        placed_image(rectangle, 0, Arc::new(RasterImage::held(id, width, height)))
    }

    #[track_caller]
    fn assert_migration_rejected(before: &DesktopState, after: &DesktopState, needle: &str) {
        let error = validate_migration(before, after).unwrap_err().to_string();
        assert!(error.contains(needle), "{error}");
    }

    #[test]
    fn only_the_last_passive_full_background_can_scale_a_small_texture() {
        let mut before = state();
        before.displays[0].scale_percent = 125;
        let output = before.outputs[0];
        let small = placed_image(output, 0, raster_image(2, 2, &[[3, 4, 8, 255]; 4]));
        let mut after = before.clone();
        after.scene_rasters = vec![small.clone()];
        after.scene_id = composition_identity(&after.scene, &after.scene_rasters);
        assert_migration_rejected(&before, &after, "native device size");
        let mut after = before.clone();
        after.capture_scene_rasters = vec![small.clone()];
        after.capture_scene_id =
            composition_identity(&after.capture_scene, &after.capture_scene_rasters);
        assert_migration_rejected(&before, &after, "native device size");

        let front = raster_element(rect(0, 0, 1, 1), 0, &[[0, 0, 0, 255]]);
        let with = |rasters: Vec<RasterSceneElement>| {
            let mut after = before.clone();
            after.background_rasters = rasters;
            after.background_id =
                composition_identity(&after.background, &after.background_rasters);
            after
        };
        validate_migration(&before, &with(vec![front.clone(), small.clone()])).unwrap();
        for wrong in [
            vec![small.clone(), front],
            vec![small.clone(), small.clone()],
            vec![placed_image(rect(0, 0, 960, 540), 0, small.image.clone())],
            vec![placed_image(
                output,
                0,
                raster_image(257, 1, &[[0, 0, 0, 255]; 257]),
            )],
        ] {
            assert_migration_rejected(&before, &with(wrong), "native device size");
        }
        let mut covered = with(vec![small.clone()]);
        covered.background.push(SolidSceneElement {
            pointer_opaque: false,
            ..tile()
        });
        covered.background_id =
            composition_identity(&covered.background, &covered.background_rasters);
        assert_migration_rejected(&before, &covered, "native device size");
        let mut claiming = small.clone();
        claiming.pointer_opaque = true;
        assert_migration_rejected(&before, &with(vec![claiming]), "cannot take the pointer");

        for output in [
            rect(0, 0, 8192, 100),
            rect(0, 0, 4096, 4096),
            rect(10, 10, 1, 20),
        ] {
            let mut base = before.clone();
            base.outputs[0] = output;
            let mut bad = with(vec![placed_image(output, 0, small.image.clone())]);
            bad.outputs[0] = output;
            assert_migration_rejected(&base, &bad, "native device size");
        }
    }

    #[test]
    fn raster_allowance_validation_cache_and_held_resolution() {
        let before = state();
        let mut after = before.clone();
        let image = raster_image(512, 512, &vec![[80, 90, 100, 120]; 512 * 512]);
        assert_eq!(image.pixels.len(), 1024 * 1024);
        let count = MAX_DESKTOP_RASTER_BYTES / image.pixels.len();
        assert!(count > 1);
        let elem = placed_image(rect(0, 0, 512, 512), 0, image);
        after.scene_rasters = vec![elem.clone(); count / 2];
        after.capture_scene_rasters = vec![elem; count - count / 2];
        after.scene_id = composition_identity(&after.scene, &after.scene_rasters);
        after.capture_scene_id =
            composition_identity(&after.capture_scene, &after.capture_scene_rasters);
        validate_migration(&before, &after).unwrap();
        after
            .background_rasters
            .push(raster_element(rect(0, 0, 1, 1), 0, &[[80, 90, 100, 120]]));
        after.background_id = composition_identity(&after.background, &after.background_rasters);
        assert_migration_rejected(&before, &after, "decoded raster bytes");

        let mut cached = raster_image(1, 1, &[[10, 20, 30, 255]]);
        validate_raster_image("test", 0, &cached).unwrap();
        validate_raster_image("test", 0, &cached).unwrap();
        let mut replacement = (*cached).clone();
        replacement.pixels = Arc::from([99, 20, 30, 255]);
        assert!(validate_raster_image("test", 0, &Arc::new(replacement)).is_err());
        Arc::make_mut(&mut cached).width = 2;
        assert!(validate_raster_image("test", 0, &cached).is_err());
        validate_raster_image("test", 0, &raster_image(1, 1, &[[40, 50, 60, 255]])).unwrap();

        let photo = raster_image(64, 64, &vec![[9, 10, 11, 255]; 64 * 64]);
        let placement = |n| placed_image(rect(0, 0, 64, 64), n, Arc::clone(&photo));
        let mut held_before = state();
        held_before.scene = vec![tile(); 2];
        held_before.scene_rasters = vec![placement(2)];
        held_before.scene_id = composition_identity(&held_before.scene, &held_before.scene_rasters);
        let mut held_after = held_before.clone();
        held_after.scene.push(held_after.scene[0].clone());
        held_after.scene_rasters = vec![placement(3)];
        held_after.scene_id = composition_identity(&held_after.scene, &held_after.scene_rasters);
        let mut sent = held_after.clone();
        sent.scene_rasters = vec![RasterSceneElement {
            image: Arc::new(RasterImage::held(photo.id.clone(), 64, 64)),
            ..placement(3)
        }];
        let named = serde_json::to_string(&sent.scene_rasters).unwrap();
        let carried = serde_json::to_string(&held_after.scene_rasters).unwrap();
        assert!(named.len() * 20 < carried.len() && !named.contains("CQoL"));
        let mut resolved: DesktopState =
            serde_json::from_str(&serde_json::to_string(&sent).unwrap()).unwrap();
        assert!(resolved.scene_rasters[0].image.is_held());
        resolved
            .resolve_held_raster_images_from(&held_before)
            .unwrap();
        assert_eq!(resolved.scene_rasters, held_after.scene_rasters);
        assert!(Arc::ptr_eq(
            &resolved.scene_rasters[0].image,
            &held_before.scene_rasters[0].image
        ));
        validate_migration(&held_before, &resolved).unwrap();

        let mut missing = before.clone();
        missing.scene_rasters = vec![held_image(rect(0, 0, 1, 1), "0".repeat(64), 1, 1)];
        assert!(missing
            .resolve_held_raster_images_from(&before)
            .unwrap_err()
            .to_string()
            .contains("not holding"));

        let mut holding = before;
        holding.scene_rasters = vec![raster_element(rect(5, 7, 1, 1), 0, &[[128, 0, 0, 128]])];
        holding.scene_id = composition_identity(&holding.scene, &holding.scene_rasters);
        let held_id = holding.scene_rasters[0].image.id.clone();
        let mut lying = holding.clone();
        lying.scene_rasters = vec![held_image(rect(5, 7, 4, 4), held_id, 4, 4)];
        lying.resolve_held_raster_images_from(&holding).unwrap();
        lying.scene_id = composition_identity(&lying.scene, &lying.scene_rasters);
        assert_migration_rejected(&holding, &lying, "native device size");
    }

    #[test]
    fn raster_wire_premultiplied_placement_order_and_background_rules() {
        let raster = raster_element(rect(5, 7, 2, 1), 0, &[[128, 0, 0, 128], [0, 200, 0, 200]]);
        let encoded = serde_json::to_string(&raster).unwrap();
        assert_eq!(
            serde_json::from_str::<RasterSceneElement>(&encoded).unwrap(),
            raster
        );
        assert!(encoded.contains("\"pixels\":\"gAAAgADIAMg=\"") && !encoded.contains("128,0,0"));

        let before = state();
        let mut valid_scene = before.clone();
        valid_scene.scene.push(tile());
        valid_scene.scene_rasters.push(raster_element(
            rect(5, 7, 2, 1),
            1,
            &[[128, 0, 0, 128], [0, 200, 0, 200]],
        ));
        valid_scene.scene_id = composition_identity(&valid_scene.scene, &valid_scene.scene_rasters);
        validate_migration(&before, &valid_scene).unwrap();
        assert_ne!(valid_scene.scene_id, scene_identity(&valid_scene.scene));

        let valid = raster_element(rect(5, 7, 1, 1), 0, &[[128, 0, 0, 128]]);
        let mut wrong_id = valid.clone();
        Arc::make_mut(&mut wrong_id.image).pixels = Arc::from([0, 0, 0, 128]);
        let mut non_premul = valid.clone();
        let img = Arc::make_mut(&mut non_premul.image);
        img.pixels = Arc::from([255, 0, 0, 128]);
        img.id = raster_image_identity(img.width, img.height, &img.pixels);
        let mut stretched = valid;
        stretched.rectangle = SceneRect::from_logical(rect(5, 7, 2, 1));
        for (bad, needle) in [
            (wrong_id, "wrong content identity"),
            (non_premul, "premultiplied RGBA"),
            (stretched, "native device size"),
        ] {
            let mut after = before.clone();
            after.scene_rasters = vec![bad];
            after.scene_id = composition_identity(&after.scene, &after.scene_rasters);
            assert_migration_rejected(&before, &after, needle);
        }

        let pixel = [[100, 100, 100, 100]];
        let mut unordered = before.clone();
        unordered.scene.push(tile());
        unordered.scene_rasters = vec![
            raster_element(rect(5, 7, 1, 1), 1, &pixel),
            raster_element(rect(6, 7, 1, 1), 0, &pixel),
        ];
        unordered.scene_id = composition_identity(&unordered.scene, &unordered.scene_rasters);
        assert_migration_rejected(&before, &unordered, "insertion indexes must be ordered");

        let mut background = before.clone();
        let mut claiming = raster_element(rect(5, 7, 1, 1), 0, &pixel);
        claiming.pointer_opaque = true;
        background.background_rasters = vec![claiming];
        background.background_id =
            composition_identity(&background.background, &background.background_rasters);
        assert_migration_rejected(&before, &background, "cannot take the pointer");
    }
}
