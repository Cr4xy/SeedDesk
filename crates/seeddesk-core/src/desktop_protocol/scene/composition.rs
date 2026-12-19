use super::*;

use super::raster::validate_raster_elements;

/// Max primitives on the busiest display (busiest_display_primitives), sized for full shell
/// anti-aliased art at max render scale. Per-display because each output skips other outputs'
/// primitives, preventing multi-monitor setups from shedding art prematurely.
pub const MAX_SCENE_ELEMENTS: usize = 32768;

/// Max desktop-wide primitives (three displays' worth; ~45-60 B/element, under 3/4 of
/// MAX_PROTOCOL_MESSAGE_BYTES) so oversized responses cannot leave the shell frozen; tied to
/// a_whole_desktop_of_scene_still_fits_one_protocol_message.
pub const MAX_DESKTOP_SCENE_ELEMENTS: usize = 3 * MAX_SCENE_ELEMENTS;

/// Delta splice keeping held prefix/suffix so small UI updates avoid serializing/parsing ~1 MB (25k
/// primitives) inside a 144 Hz frame. Untrusted: broker rebuilds and checks identity hash,
/// rejecting mismatches so the next request resends full.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositionSplice {
    pub kept_prefix: u32,
    pub kept_suffix: u32,
}

/// Returns shared (prefix, suffix) counts for a CompositionSplice; suffix is bounded by remaining
/// length after prefix so identical lists never overlap.
#[must_use]
pub fn shared_composition_ends<T: PartialEq>(held: &[T], composed: &[T]) -> (usize, usize) {
    let shared = held.len().min(composed.len());
    let prefix = held
        .iter()
        .zip(composed)
        .take_while(|(held, composed)| held == composed)
        .count();
    let suffix = held
        .iter()
        .rev()
        .zip(composed.iter().rev())
        .take_while(|(held, composed)| held == composed)
        .count()
        .min(shared - prefix);
    (prefix, suffix)
}

/// Rebuilds a composition from a splice, checking only length bounds; callers rely on
/// validate_migration verifying the resulting identity hash.
pub(in crate::desktop_protocol) fn spliced_composition<T: Clone>(
    name: &str,
    held: &[T],
    splice: CompositionSplice,
    elements: Vec<T>,
) -> Result<Vec<T>> {
    let prefix = usize::try_from(splice.kept_prefix).unwrap_or(usize::MAX);
    let suffix = usize::try_from(splice.kept_suffix).unwrap_or(usize::MAX);
    if prefix.saturating_add(suffix) > held.len() {
        bail!(
            "desktop migration spliced the {name} onto {prefix} elements at the front and \
             {suffix} at the back of a composition holding {}",
            held.len()
        );
    }
    let mut composed = Vec::with_capacity(prefix + elements.len() + suffix);
    composed.extend_from_slice(&held[..prefix]);
    composed.extend(elements);
    composed.extend_from_slice(&held[held.len() - suffix..]);
    Ok(composed)
}

/// Content hash of elements; empty scene identity is intentionally non-zero so uncomposed state
/// never matches.
#[must_use]
pub fn scene_identity(scene: &[SolidSceneElement]) -> u64 {
    composition_identity(scene, &[])
}

#[must_use]
pub fn composition_identity(scene: &[SolidSceneElement], rasters: &[RasterSceneElement]) -> u64 {
    // FNV-1a, which is a few instructions per byte and changes in every bit
    // for a single changed pixel — and is not a cryptographic promise, because
    // nothing here is defending against a chosen collision.
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x1000_0000_01b3;
    let mut hash = OFFSET;
    let mut eat = |byte: u8| {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    };
    for element in scene {
        eat(b's');
        for value in [
            element.rectangle.x,
            element.rectangle.y,
            element.rectangle.width,
            element.rectangle.height,
        ] {
            for byte in value.to_le_bytes() {
                eat(byte);
            }
        }
        for byte in element.rgba {
            eat(byte);
        }
        eat(u8::from(element.pointer_opaque));
    }
    for element in rasters {
        eat(b'r');
        for byte in element.solid_elements_before.to_le_bytes() {
            eat(byte);
        }
        for value in [
            element.rectangle.x,
            element.rectangle.y,
            element.rectangle.width,
            element.rectangle.height,
        ] {
            for byte in value.to_le_bytes() {
                eat(byte);
            }
        }
        for byte in element.image.id.as_bytes() {
            eat(*byte);
        }
        eat(0);
        for byte in element.image.width.to_le_bytes() {
            eat(byte);
        }
        for byte in element.image.height.to_le_bytes() {
            eat(byte);
        }
        eat(u8::from(element.pointer_opaque));
    }
    hash
}
/// Counts primitives on the busiest display (matching renderer per-output filtering;
/// validate_display_layout guarantees a partition). With zero outputs, returns the whole list count
/// so headless compositions stay bounded.
#[must_use]
pub fn busiest_display_primitives(
    scene: &[SolidSceneElement],
    scene_rasters: &[RasterSceneElement],
    background: &[SolidSceneElement],
    background_rasters: &[RasterSceneElement],
    outputs: &[Rect],
) -> usize {
    if outputs.is_empty() {
        return scene.len() + scene_rasters.len() + background.len() + background_rasters.len();
    }
    // One walk of the compositions rather than one per display: the list is
    // tens of thousands of elements and this is asked inside the broker's
    // event loop, and once per rung of the generation's own detail ladder.
    let mut drawn = vec![0_usize; outputs.len()];
    for element in scene.iter().chain(background) {
        for (count, output) in drawn.iter_mut().zip(outputs) {
            if element.rectangle.intersects(*output) {
                *count += 1;
            }
        }
    }
    for element in scene_rasters.iter().chain(background_rasters) {
        for (count, output) in drawn.iter_mut().zip(outputs) {
            if element.rectangle.intersects(*output) {
                *count += 1;
            }
        }
    }
    drawn.into_iter().max().unwrap_or(0)
}

/// Both foreground compositions carry input metadata and native-sized art.
/// Only the shared desktop background can carry a scaled, passive underlay.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::desktop_protocol) enum CompositionLayer {
    Foreground,
    Background,
}

pub(in crate::desktop_protocol) struct Composition<'a> {
    pub(in crate::desktop_protocol) name: &'static str,
    pub(in crate::desktop_protocol) elements: &'a [SolidSceneElement],
    pub(in crate::desktop_protocol) rasters: &'a [RasterSceneElement],
    pub(in crate::desktop_protocol) identity: u64,
    pub(in crate::desktop_protocol) held: &'a [SolidSceneElement],
    pub(in crate::desktop_protocol) held_rasters: &'a [RasterSceneElement],
    pub(in crate::desktop_protocol) held_identity: u64,
    pub(in crate::desktop_protocol) layer: CompositionLayer,
}

/// Validates a composition against its claimed identity: unchanged identities allow empty
/// shorthand, while renamed ones must match the exact hash so the broker never trusts an unverified
/// claim.
pub(in crate::desktop_protocol) fn validate_composition(
    composition: &Composition,
    outputs: &[Rect],
    displays: &[DesktopDisplay],
) -> Result<()> {
    let Composition {
        name,
        elements,
        rasters,
        identity,
        held,
        held_rasters,
        held_identity,
        layer,
    } = *composition;
    if identity == held_identity {
        // Accept both empty shorthand (wire response) and the full equal held list (post-broker
        // expansion), rejecting any other mutation under the same identity to prevent a frozen
        // shell.
        let shorthand = elements.is_empty() && rasters.is_empty();
        if !shorthand && (elements != held || rasters != held_rasters) {
            bail!("desktop migration changed the {name} without renaming it");
        }
        return Ok(());
    }
    if identity != composition_identity(elements, rasters) {
        bail!("desktop migration returned a {name} that is not the one it named");
    }
    // A renamed composition is the one the broker has not already accepted, so
    // it is the only one whose elements have to be read. Each rejection below
    // names the element it refused rather than the rule that refused it.
    if layer == CompositionLayer::Background {
        if let Some((index, element)) = elements
            .iter()
            .enumerate()
            .find(|(_, element)| element.pointer_opaque)
        {
            bail!(
                "desktop migration produced a pointer-opaque element at index {index} of {} in \
                 the {name}, {}x{} at ({}, {}) scene units; this composition is drawn under \
                 every window and cannot take the pointer away from one",
                elements.len(),
                element.rectangle.width,
                element.rectangle.height,
                element.rectangle.x,
                element.rectangle.y
            );
        }
        if let Some((index, element)) = rasters
            .iter()
            .enumerate()
            .find(|(_, element)| element.pointer_opaque)
        {
            bail!(
                "desktop migration produced a pointer-opaque raster at index {index} of {} in \
                 the {name}, {}x{} at ({}, {}) scene units; this composition is drawn under \
                 every window and cannot take the pointer away from one",
                rasters.len(),
                element.rectangle.width,
                element.rectangle.height,
                element.rectangle.x,
                element.rectangle.y
            );
        }
    }
    if let Some((index, element)) = elements
        .iter()
        .enumerate()
        .find(|(_, element)| element.rgba[3] == 0)
    {
        bail!(
            "desktop migration produced an invisible element at index {index} of {} in the \
             {name}, {}x{} at ({}, {}) scene units, rgba {:?}; an element at alpha 0 draws \
             nothing and must not be composed at all",
            elements.len(),
            element.rectangle.width,
            element.rectangle.height,
            element.rectangle.x,
            element.rectangle.y,
            element.rgba
        );
    }
    if let Some((index, element)) = elements
        .iter()
        .enumerate()
        .find(|(_, element)| !is_premultiplied(element.rgba))
    {
        bail!(
            "desktop migration produced an element with a color channel greater than alpha at \
             index {index} of {} in the {name}, {}x{} at ({}, {}) scene units, rgba {:?}; an \
             element's color must be premultiplied",
            elements.len(),
            element.rectangle.width,
            element.rectangle.height,
            element.rectangle.x,
            element.rectangle.y,
            element.rgba
        );
    }
    if !outputs.is_empty() {
        if let Some((index, element)) = elements
            .iter()
            .enumerate()
            .find(|(_, element)| !outputs.iter().any(|output| element.rectangle.fits(*output)))
        {
            bail!(
                "desktop migration produced an element outside every output at index {index} of \
                 {} in the {name}, {}x{} at ({}, {}) scene units, spanning x {}..{} and y \
                 {}..{}, rgba {:?}; an element must lie wholly inside one of {}",
                elements.len(),
                element.rectangle.width,
                element.rectangle.height,
                element.rectangle.x,
                element.rectangle.y,
                element.rectangle.x,
                element.rectangle.right(),
                element.rectangle.y,
                element.rectangle.bottom(),
                element.rgba,
                describe_output_scene_bounds(outputs)
            );
        }
    }
    validate_raster_elements(name, layer, elements.len(), rasters, outputs, displays)?;
    Ok(())
}

/// Formats output bounds in scene units rather than Rect's logical pixels so they match the
/// scene-unit coordinates printed by rejected elements.
fn describe_output_scene_bounds(outputs: &[Rect]) -> String {
    let described = outputs
        .iter()
        .map(|output| {
            format!(
                "x {}..{} y {}..{}",
                i64::from(output.x) * i64::from(SCENE_UNITS_PER_PIXEL),
                i64::from(output.right()) * i64::from(SCENE_UNITS_PER_PIXEL),
                i64::from(output.y) * i64::from(SCENE_UNITS_PER_PIXEL),
                i64::from(output.bottom()) * i64::from(SCENE_UNITS_PER_PIXEL)
            )
        })
        .collect::<Vec<_>>();
    format!("[{}]", described.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::{display::display, state::state};

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn solid(rectangle: Rect, rgba: [u8; 4], pointer_opaque: bool) -> SolidSceneElement {
        SolidSceneElement {
            rectangle: SceneRect::from_logical(rectangle),
            rgba,
            pointer_opaque,
        }
    }

    fn set_scene(state: &mut DesktopState, scene: Vec<SolidSceneElement>) {
        state.scene_id = scene_identity(&scene);
        state.scene = scene;
    }

    fn set_background(state: &mut DesktopState, background: Vec<SolidSceneElement>) {
        state.background_id = scene_identity(&background);
        state.background = background;
    }

    fn set_capture(state: &mut DesktopState, capture: Vec<SolidSceneElement>) {
        state.capture_scene_id = scene_identity(&capture);
        state.capture_scene = capture;
    }

    #[track_caller]
    fn filler(origin: i32, modulo: usize, count: usize) -> Vec<SolidSceneElement> {
        (0..count)
            .map(|index| {
                let dx = i32::try_from(index % modulo).expect("a bounded index fits i32");
                element(rect(origin + dx, 0, 2, 2))
            })
            .collect()
    }

    #[track_caller]
    fn far_solid(far: i32, index: usize, pointer_opaque: bool) -> SolidSceneElement {
        let dx = i32::try_from(index % 1000).expect("a bounded index fits i32");
        solid(rect(far - dx - 4, far - 4, 3, 3), [200; 4], pointer_opaque)
    }

    #[track_caller]
    fn splice_scene(
        base: &DesktopState,
        previous: &[SolidSceneElement],
        composed: &[SolidSceneElement],
    ) -> (DesktopState, usize, usize) {
        let (prefix, suffix) = shared_composition_ends(previous, composed);
        let mut after = base.clone();
        after.scene = composed[prefix..composed.len() - suffix].to_vec();
        after.scene_id = scene_identity(composed);
        after.scene_splice = Some(CompositionSplice {
            kept_prefix: u32::try_from(prefix).unwrap(),
            kept_suffix: u32::try_from(suffix).unwrap(),
        });
        (after, prefix, suffix)
    }

    #[track_caller]
    fn refused_migration(before: &DesktopState, after: &DesktopState) -> String {
        format!("{:#}", validate_migration(before, after).unwrap_err())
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
    #[test]
    fn scene_identity_shorthand_request_stripping_and_splices() {
        let before = shell_state();
        let mut kept = before.clone();
        kept.scene.clear();
        kept.pointer = Point { x: 11.0, y: 12.0 };
        validate_migration(&before, &kept).unwrap();
        kept.adopt_unchanged_scene_from(&before);
        assert_eq!(
            (&kept.scene, kept.scene_id),
            (&before.scene, before.scene_id)
        );

        for (mutate, needle) in [
            (
                (|s: &mut DesktopState| s.scene[0].rgba = [99, 99, 99, 255])
                    as fn(&mut DesktopState),
                "",
            ),
            (
                |s| {
                    s.scene[0].rgba = [99, 99, 99, 255];
                    s.scene_id = s.scene_id.wrapping_add(1);
                },
                "",
            ),
            (
                |s| {
                    s.background = vec![element(rect(0, 0, 40, 20))];
                    s.background_id = scene_identity(&s.background).wrapping_add(1);
                },
                "desktop background",
            ),
        ] {
            let mut after = before.clone();
            mutate(&mut after);
            let err = refused_migration(&before, &after);
            assert!(err.contains(needle), "{err}");
        }

        let mut held = shell_state();
        held.appearance.held_desktop_frame = Some(HeldDesktopFrame {
            frame: 73,
            presented: true,
        });
        let req = held.for_generation();
        assert!(req.scene.is_empty() && req.appearance.cursor.is_empty());
        assert_eq!(
            req.appearance.cursor_presentation,
            CursorPresentation::Generation
        );
        assert_eq!(
            (
                req.scene_id,
                &req.windows,
                req.appearance.held_desktop_frame,
                req.appearance.background_rgba
            ),
            (
                held.scene_id,
                &held.windows,
                held.appearance.held_desktop_frame,
                held.appearance.background_rgba
            )
        );

        let elem = solid(rect(4, 5, 6, 7), [1, 2, 3, 255], false);
        let base_id = scene_identity(std::slice::from_ref(&elem));
        assert_eq!(base_id, scene_identity(std::slice::from_ref(&elem)));
        assert_ne!(base_id, scene_identity(&[]));
        for changed in [
            solid(rect(5, 5, 6, 7), [1, 2, 3, 255], false),
            solid(rect(4, 5, 6, 8), [1, 2, 3, 255], false),
            solid(rect(4, 5, 6, 7), [1, 2, 4, 255], false),
            solid(rect(4, 5, 6, 7), [1, 2, 3, 255], true),
        ] {
            assert_ne!(base_id, scene_identity(std::slice::from_ref(&changed)));
        }
        let other = SolidSceneElement {
            rgba: [9, 9, 9, 255],
            ..elem.clone()
        };
        assert_ne!(
            scene_identity(&[elem.clone(), other.clone()]),
            scene_identity(&[other, elem])
        );

        let bg_before = state();
        let mut bg_after = bg_before.clone();
        set_background(&mut bg_after, vec![element(rect(0, 0, 40, 20))]);
        assert_eq!(bg_after.scene_id, bg_before.scene_id);
        validate_migration(&bg_before, &bg_after).unwrap();
        let mut bg_held = bg_after.clone();
        bg_held.adopt_unchanged_scene_from(&bg_before);
        assert_eq!(
            (&bg_held.scene, &bg_held.background),
            (&bg_before.scene, &bg_after.background)
        );

        let item = |w| element(rect(0, 0, w, 20));
        let mut sp_before = state();
        set_scene(&mut sp_before, (1..=8).map(item).collect());
        let mut composed = sp_before.scene.clone();
        composed[4] = item(400);
        let (mut sp_after, prefix, suffix) = splice_scene(&sp_before, &sp_before.scene, &composed);
        assert_eq!((prefix, suffix, sp_after.scene.len()), (4, 3, 1));
        sp_after
            .resolve_composition_splices_from(&sp_before)
            .unwrap();
        assert_eq!((&sp_after.scene, sp_after.scene_splice), (&composed, None));
        validate_migration(&sp_before, &sp_after).unwrap();

        let mut stale = sp_before.scene.clone();
        stale.insert(0, item(99));
        let mut stale_composed = stale.clone();
        stale_composed[5] = item(400);
        let (mut stale_after, _, _) = splice_scene(&sp_before, &stale, &stale_composed);
        stale_after
            .resolve_composition_splices_from(&sp_before)
            .unwrap();
        assert_ne!(stale_after.scene, stale_composed);
        assert!(refused_migration(&sp_before, &stale_after).contains("declarative scene"));

        let mut short_before = state();
        set_scene(&mut short_before, vec![item(40)]);
        let mut short_after = short_before.clone();
        short_after.scene = Vec::new();
        short_after.scene_splice = Some(CompositionSplice {
            kept_prefix: 1,
            kept_suffix: 1,
        });
        assert!(format!(
            "{:#}",
            short_after
                .resolve_composition_splices_from(&short_before)
                .unwrap_err()
        )
        .contains("declarative scene"));
    }

    #[test]
    fn scene_element_bounds_premultiplied_alpha_and_diagnostics() {
        let before = state();
        let mut opaque = before.clone();
        set_scene(
            &mut opaque,
            vec![solid(rect(0, 1046, 1920, 34), [22, 22, 22, 255], true)],
        );
        validate_migration(&before, &opaque).unwrap();
        opaque.scene[0].rectangle.y = 1060 * SCENE_UNITS_PER_PIXEL;
        opaque.scene_id = scene_identity(&opaque.scene);
        assert!(validate_migration(&before, &opaque).is_err());

        let mut bg_opaque = before.clone();
        let claiming = SolidSceneElement {
            pointer_opaque: true,
            ..element(rect(0, 0, 40, 20))
        };
        set_background(&mut bg_opaque, vec![claiming.clone()]);
        assert!(refused_migration(&before, &bg_opaque).contains("cannot take the pointer"));
        set_background(&mut bg_opaque, Vec::new());
        set_scene(&mut bg_opaque, vec![claiming]);
        validate_migration(&before, &bg_opaque).unwrap();

        let mut overshoot = before.clone();
        set_scene(
            &mut overshoot,
            vec![
                solid(rect(0, 0, 10, 10), [255; 4], false),
                solid(rect(1_900, 7, 64, 9), [12, 34, 56, 200], false),
            ],
        );
        let err = refused_migration(&before, &overshoot);
        for needle in [
            "index 1 of 2".to_owned(),
            format!(
                "{}x{}",
                64 * SCENE_UNITS_PER_PIXEL,
                9 * SCENE_UNITS_PER_PIXEL
            ),
            format!(
                "x {}..{}",
                1_900 * SCENE_UNITS_PER_PIXEL,
                1_964 * SCENE_UNITS_PER_PIXEL
            ),
            "[12, 34, 56, 200]".to_owned(),
            format!("x 0..{}", 1_920 * SCENE_UNITS_PER_PIXEL),
        ] {
            assert!(err.contains(&needle), "{needle} missing in {err}");
        }

        let setters: [fn(&mut DesktopState, Vec<SolidSceneElement>); 3] =
            [set_scene, set_capture, set_background];
        for apply in setters {
            let composed = |rgba| {
                let mut s = before.clone();
                apply(&mut s, vec![solid(rect(1, 2, 3, 4), rgba, false)]);
                s
            };
            validate_migration(&before, &composed([40; 4])).unwrap();
            for over in [[41, 0, 0, 40], [0, 41, 0, 40], [0, 0, 255, 40]] {
                let err = refused_migration(&before, &composed(over));
                assert!(
                    err.contains("greater than alpha") && err.contains(&format!("{over:?}")),
                    "{err}"
                );
            }
        }

        let mut invisible = before.clone();
        set_scene(
            &mut invisible,
            vec![solid(rect(1, 2, 3, 4), [9, 9, 9, 0], false)],
        );
        let err = refused_migration(&before, &invisible);
        assert!(
            err.contains("index 0 of 1") && err.contains("[9, 9, 9, 0]"),
            "{err}"
        );

        let mut oversized = before.clone();
        set_scene(
            &mut oversized,
            vec![solid(rect(0, 0, 1, 1), [255; 4], false); MAX_SCENE_ELEMENTS + 3],
        );
        assert!(refused_migration(&before, &oversized)
            .contains(&format!("{} scene elements", MAX_SCENE_ELEMENTS + 3)));
    }

    #[test]
    fn scene_element_budgets_per_display_and_aggregate() {
        let before = state();
        let mut combined = before.clone();
        let half = MAX_SCENE_ELEMENTS / 2 + 2;
        set_scene(&mut combined, filler(0, 1000, half));
        set_background(&mut combined, filler(0, 1000, half));
        assert!(refused_migration(&before, &combined)
            .contains("across its scene and its desktop background"));

        let mut tri = state();
        tri.outputs = (0..3).map(|i| rect(i * 1_920, 0, 1_920, 1_080)).collect();
        tri.displays = (0..3)
            .map(|i| display(&format!("card0-DP-{}", i + 1), i == 0))
            .collect();
        let mut over_msg = tri.clone();
        set_scene(&mut over_msg, filler(0, 1_000, MAX_SCENE_ELEMENTS));
        set_capture(&mut over_msg, filler(0, 1_000, MAX_SCENE_ELEMENTS));
        let mut bg = filler(1_920, 1_000, MAX_SCENE_ELEMENTS);
        bg.extend(filler(3_840, 1_000, 1));
        set_background(&mut over_msg, bg);
        assert!(refused_migration(&tri, &over_msg).contains(
            "across its visible scene, application-capture scene, and desktop background"
        ));

        let mut dual = state();
        dual.outputs.push(rect(1_920, 0, 1_920, 1_080));
        dual.displays.push(display("card0-DP-2", false));
        let mut spread = dual.clone();
        let mut both = filler(0, 900, MAX_SCENE_ELEMENTS);
        both.extend(filler(1_920, 900, MAX_SCENE_ELEMENTS));
        set_scene(&mut spread, both);
        assert_eq!(
            busiest_display_primitives(&spread.scene, &[], &[], &[], &spread.outputs),
            MAX_SCENE_ELEMENTS
        );
        validate_migration(&dual, &spread).unwrap();

        let mut crowded = spread;
        crowded.scene.extend(filler(0, 900, 1));
        crowded.scene_id = scene_identity(&crowded.scene);
        assert!(refused_migration(&dual, &crowded).contains(&format!(
            "put {} scene elements on one display",
            MAX_SCENE_ELEMENTS + 1
        )));
    }

    #[test]
    fn scene_wire_message_ceilings_for_solids_and_rasters() {
        let far = MAX_DESKTOP_COORDINATE - 4;
        let mut solids_only = state();
        solids_only.outputs = vec![rect(0, 0, far, far)];
        let fill = |opaque| {
            (0..MAX_SCENE_ELEMENTS)
                .map(|i| far_solid(far, i, opaque))
                .collect()
        };
        set_scene(&mut solids_only, fill(true));
        set_capture(&mut solids_only, fill(true));
        set_background(&mut solids_only, fill(false));
        let encoded = serde_json::to_string(&solids_only).unwrap();
        assert!(
            encoded.len() * 4 <= MAX_PROTOCOL_MESSAGE_BYTES * 3,
            "{} bytes",
            encoded.len()
        );

        let mut mixed = state();
        mixed.outputs = vec![rect(0, 0, far, far)];
        let raster_count = MAX_RASTER_SCENE_ELEMENTS * 3;
        let solid_count = MAX_DESKTOP_SCENE_ELEMENTS - raster_count;
        let per = solid_count / 3;
        mixed.scene = (0..per).map(|i| far_solid(far, i, false)).collect();
        mixed.capture_scene = (per..per * 2).map(|i| far_solid(far, i, false)).collect();
        mixed.background = (per * 2..solid_count)
            .map(|i| far_solid(far, i, false))
            .collect();
        let small = raster_image(1, 1, &[[80, 90, 100, 120]]);
        let mut rem = MAX_DESKTOP_RASTER_BYTES / 4;
        let images: Vec<_> = (0..raster_count)
            .map(|i| {
                let avail = (rem - (raster_count - i - 1)).min(MAX_RASTER_IMAGE_PIXELS);
                let width = avail.min(MAX_RASTER_IMAGE_EXTENT as usize);
                let height = avail / width;
                assert!((1..=MAX_RASTER_IMAGE_EXTENT as usize).contains(&height));
                let pixels = width * height;
                rem -= pixels;
                if pixels == 1 {
                    Arc::clone(&small)
                } else {
                    raster_image(
                        width as u32,
                        height as u32,
                        &vec![[80, 90, 100, 120]; pixels],
                    )
                }
            })
            .collect();
        assert_eq!(rem, 0);
        let rasters = |solids: usize, slice: &[Arc<RasterImage>]| -> Vec<RasterSceneElement> {
            slice
                .iter()
                .map(|image| {
                    let (w, h) = (
                        i32::try_from(image.width).unwrap(),
                        i32::try_from(image.height).unwrap(),
                    );
                    RasterSceneElement {
                        solid_elements_before: u32::try_from(solids).unwrap(),
                        rectangle: SceneRect::from_logical(rect(far - w, far - h, w, h)),
                        image: Arc::clone(image),
                        pointer_opaque: false,
                    }
                })
                .collect()
        };
        mixed.scene_rasters = rasters(mixed.scene.len(), &images[..MAX_RASTER_SCENE_ELEMENTS]);
        mixed.capture_scene_rasters = rasters(
            mixed.capture_scene.len(),
            &images[MAX_RASTER_SCENE_ELEMENTS..MAX_RASTER_SCENE_ELEMENTS * 2],
        );
        mixed.background_rasters = rasters(
            mixed.background.len(),
            &images[MAX_RASTER_SCENE_ELEMENTS * 2..],
        );
        assert_eq!(
            mixed
                .scene_rasters
                .iter()
                .chain(&mixed.capture_scene_rasters)
                .chain(&mixed.background_rasters)
                .map(|r| r.image.pixels.len())
                .sum::<usize>(),
            MAX_DESKTOP_RASTER_BYTES
        );
        mixed.scene_id = composition_identity(&mixed.scene, &mixed.scene_rasters);
        mixed.capture_scene_id =
            composition_identity(&mixed.capture_scene, &mixed.capture_scene_rasters);
        mixed.background_id = composition_identity(&mixed.background, &mixed.background_rasters);
        let wire = serde_json::to_vec(&DesktopResponse::Updated {
            state: mixed,
            action: DesktopAction::None,
            samples: Vec::new(),
        })
        .unwrap();
        assert!(
            (wire.len() + 1) * 4 <= MAX_PROTOCOL_MESSAGE_BYTES * 3,
            "{} bytes",
            wire.len() + 1
        );
    }

    fn shell_state() -> DesktopState {
        let mut state = state();
        set_scene(
            &mut state,
            vec![solid(rect(0, 1046, 1920, 34), [22, 22, 22, 255], true)],
        );
        state
    }

    fn element(rectangle: Rect) -> SolidSceneElement {
        SolidSceneElement {
            rectangle: SceneRect::from_logical(rectangle),
            rgba: [10, 20, 30, 255],
            pointer_opaque: false,
        }
    }
}
