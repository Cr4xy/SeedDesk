use super::{
    output_scene_changed, output_shows_pointer_move, point_claimed_by_shell,
    pointer_constraint_may_be_granted, pointer_constraint_region, prepare_texture_repaint_damage,
    rect, rectangle_is_fully_covered, released_pointer_position, rgba_f32, shell_art_element,
    CursorPlaneRenderElement, CursorPlaneState, DamageRegions, ShellArtRenderElement,
    ShellArtState, MAX_OCCLUDING_RUNS, MAX_SCENE_DAMAGE_RECTS, POINTER_REGION_RECTS,
};
use crate::desktop_protocol::{
    raster_image_identity, CursorSpan, DesktopAppearance, RasterImage, RasterSceneElement,
    SceneRect, SolidSceneElement, SCENE_UNITS_PER_PIXEL,
};
use crate::model::{Point, PointerRegion, Rect};
use smithay::{
    backend::renderer::element::Kind,
    utils::{Logical, Point as SmithayPoint, Rectangle as SmithayRectangle, Size as SmithaySize},
    wayland::compositor::{RectangleKind, RegionAttributes},
};
use smithay::{
    backend::renderer::{
        damage::OutputDamageTracker,
        element::{Element, RenderElement},
        test::{DummyFrame, DummyFramebuffer, DummyRenderer},
    },
    utils::{Rectangle, Transform},
};
use std::sync::Arc;

/// Implements `DummyRenderer` to verify batching, painter's order, and damage rectangles using the
/// same draw body as the display's fallback path (displays normally receive a single textured
/// quad).
impl RenderElement<DummyRenderer> for ShellArtRenderElement {
    fn draw(
        &self,
        frame: &mut DummyFrame,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, smithay::utils::Physical>,
        damage: &[Rectangle<i32, smithay::utils::Physical>],
        _opaque_regions: &[Rectangle<i32, smithay::utils::Physical>],
    ) -> Result<(), smithay::backend::renderer::test::DummyError> {
        self.draw_runs::<DummyRenderer>(frame, src, dst, damage)
    }
}

impl RenderElement<RecordingRenderer> for ShellArtRenderElement {
    fn draw(
        &self,
        frame: &mut RecordingFrame,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, smithay::utils::Physical>,
        damage: &[Rectangle<i32, smithay::utils::Physical>],
        _opaque_regions: &[Rectangle<i32, smithay::utils::Physical>],
    ) -> Result<(), smithay::backend::renderer::test::DummyError> {
        self.draw_runs::<RecordingRenderer>(frame, src, dst, damage)
    }
}

/// Scene and desktop compositions use retained textures because they hold thousands of mostly
/// stable runs, whereas the cursor moves every pointer event and would redraw a display-sized
/// texture on every sample.
#[test]
fn the_compositions_are_kept_in_a_texture_and_the_arrow_is_not() {
    assert!(ShellArtState::scene().keeps_a_texture());
    assert!(!ShellArtState::cursor().keeps_a_texture());
    assert!(
        !ShellArtState::held_desktop().keeps_a_texture(),
        "a held frame already consists of output-sized uploaded images"
    );
    // An unpainted retained-texture element must not be offered to a display, or uninitialized
    // texture memory would be displayed.
    let grid = desktop_grid();
    let mut budget = MAX_OCCLUDING_RUNS;
    assert!(ShellArtState::scene()
        .element(grid, &mut budget)
        .painted
        .is_none());
}

#[test]
fn a_held_desktop_and_live_overlay_rebuild_one_opaque_retained_composition() {
    // 3440 device pixels at 175% occupy 1966 rounded logical pixels. That
    // deliberately exercises the fractional edge the real output grid must
    // clip while deciding that its held raster covers the whole scanout.
    let grid = crate::scene::OutputGrid {
        rectangle: rect(1920, 0, 1966, 823),
        device_width: 3440,
        device_height: 1440,
        scale_percent: 175,
    };
    let pixels = Arc::<[u8]>::from([17, 31, 47, 255]);
    let raster = RasterSceneElement {
        solid_elements_before: 0,
        rectangle: SceneRect::from_logical(grid.rectangle),
        image: Arc::new(RasterImage {
            id: raster_image_identity(1, 1, &pixels),
            width: 1,
            height: 1,
            pixels,
        }),
        pointer_opaque: false,
    };
    let overlay = [solid(
        rect(grid.rectangle.x + 10, 10, 40, 30),
        [0, 0, 0, 112],
        false,
    )];
    let mut art = ShellArtState::scene();
    art.refresh_with_raster_base(&overlay, &[], 7, &[raster], 1, grid);
    assert!(
        art.keeps_a_texture(),
        "the frozen desktop and translucent overlay need one damage history"
    );
    assert_eq!(art.runs.len(), 1);
    assert_eq!(art.rasters.len(), 1);
    assert_eq!(
        art.rasters[0].solid_runs_before,
        art.runs.len(),
        "the held pixels must paint behind every live overlay run"
    );
    let whole = Rectangle::from_size((grid.device_width, grid.device_height).into());
    let narrow = phys_rect(30, 20, 4, 3);
    let mut ordinary_damage = DamageRegions::default();
    ordinary_damage.add(narrow);
    prepare_texture_repaint_damage(&mut ordinary_damage, whole.size, false);
    assert_eq!(
        ordinary_damage.as_slice(),
        &[narrow],
        "ordinary shell art must keep its bounded texture repaint"
    );
    let mut texture_damage = DamageRegions::default();
    texture_damage.add(narrow);
    prepare_texture_repaint_damage(&mut texture_damage, whole.size, true);
    assert_eq!(
        texture_damage.as_slice(),
        &[whole],
        "one narrow moving edge must rebuild the complete retained composition"
    );
    let mut budget = MAX_OCCLUDING_RUNS;
    let element = art.element(grid, &mut budget);
    let painted = draw_recorded(&element, element.src(), whole, &[whole]);
    assert_eq!(
        painted.first().map(|paint| paint.0),
        Some([17, 31, 47, 255])
    );
    assert_eq!(painted.last().map(|paint| paint.0), Some([0, 0, 0, 112]));
    assert_eq!(
        element.opaque_regions(1.0.into()).as_ref(),
        &[Rectangle::from_size(
            (grid.device_width, grid.device_height).into()
        )],
        "live clients behind the held pixels need no rendering"
    );
    assert_eq!(budget, MAX_OCCLUDING_RUNS - 1);

    art.refresh(&overlay, &[], 7, grid);
    assert!(
        art.changed
            .as_slice()
            .iter()
            .any(|region| region.contains_rect(whole)),
        "removing the held base must replace every pixel it supplied"
    );
    let element = art.element(grid, &mut budget);
    assert!(
        element.opaque_regions(1.0.into()).is_empty(),
        "a translucent live overlay is not an opaque output base"
    );
}

/// Drives `ShellArtState` for a scene the same way `frame_elements` builds a scanout element on a
/// live display.
fn scene_art_element(
    art: &mut ShellArtState,
    scene: &[SolidSceneElement],
    grid: crate::scene::OutputGrid,
) -> ShellArtRenderElement {
    art.refresh_recomposed(scene, grid);
    let mut budget = MAX_OCCLUDING_RUNS;
    art.element(grid, &mut budget)
}

fn scene_art_element_with_rasters(
    art: &mut ShellArtState,
    scene: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    grid: crate::scene::OutputGrid,
) -> ShellArtRenderElement {
    art.refresh_recomposed_with_rasters(scene, rasters, grid);
    let mut budget = MAX_OCCLUDING_RUNS;
    art.element(grid, &mut budget)
}

fn declared_opaque_regions(element: &ShellArtRenderElement) -> usize {
    element.opaque_regions(1.0.into()).len()
}

/// Drives `ShellArtState` for a cursor the same way `frame_elements` builds a scanout element on a
/// live display.
fn cursor_art_element(
    art: &mut ShellArtState,
    pointer: Point,
    cursor: &[CursorSpan],
    grid: crate::scene::OutputGrid,
) -> ShellArtRenderElement {
    art.refresh_cursor(pointer, grid, cursor);
    let mut budget = MAX_OCCLUDING_RUNS;
    art.element(grid, &mut budget)
}

/// An arrow the shape the generation really hands over: a stack of rows
/// whose ends are partly covered, so every row is its own run and most of
/// them carry an alpha below full.
fn anti_aliased_cursor(rows: i32) -> Vec<CursorSpan> {
    (0..rows)
        .flat_map(|row| {
            let width = 1 + row / 2;
            [
                CursorSpan {
                    dx: 0,
                    dy: row * SCENE_UNITS_PER_PIXEL,
                    width: width * SCENE_UNITS_PER_PIXEL,
                    height: SCENE_UNITS_PER_PIXEL,
                    rgba: [242, 242, 242, 255],
                },
                CursorSpan {
                    dx: width * SCENE_UNITS_PER_PIXEL,
                    dy: row * SCENE_UNITS_PER_PIXEL,
                    width: SCENE_UNITS_PER_PIXEL,
                    height: SCENE_UNITS_PER_PIXEL,
                    rgba: [121, 121, 121, 128],
                },
            ]
        })
        .collect()
}

fn phys_rect(x: i32, y: i32, width: i32, height: i32) -> Rectangle<i32, smithay::utils::Physical> {
    Rectangle::new((x, y).into(), (width, height).into())
}

fn solid(rectangle: Rect, rgba: [u8; 4], pointer_opaque: bool) -> SolidSceneElement {
    SolidSceneElement {
        rectangle: SceneRect::from_logical(rectangle),
        rgba,
        pointer_opaque,
    }
}

fn unscaled_grid() -> crate::scene::OutputGrid {
    crate::scene::OutputGrid::unscaled(rect(0, 0, 100, 80))
}

fn shell_scene() -> Vec<SolidSceneElement> {
    vec![
        solid(rect(4, 6, 20, 10), [26, 32, 26, 255], true),
        solid(rect(8, 40, 5, 1), [136, 204, 136, 170], false),
    ]
}

struct DummyOutput {
    tracker: OutputDamageTracker,
    renderer: DummyRenderer,
    framebuffer: DummyFramebuffer,
    background: [f32; 4],
}

impl DummyOutput {
    fn new(width: i32, height: i32) -> Self {
        Self {
            tracker: OutputDamageTracker::new((width, height), 1.0, Transform::Normal),
            renderer: DummyRenderer,
            framebuffer: DummyFramebuffer,
            background: rgba_f32(DesktopAppearance::default().background_rgba),
        }
    }

    #[track_caller]
    fn render(
        &mut self,
        age: usize,
        elements: &[ShellArtRenderElement],
    ) -> Option<Vec<Rectangle<i32, smithay::utils::Physical>>> {
        self.tracker
            .render_output(
                &mut self.renderer,
                &mut self.framebuffer,
                age,
                elements,
                self.background,
            )
            .expect("dummy render succeeds")
            .damage
            .cloned()
    }
}

#[test]
fn an_unchanged_scene_repaints_nothing() {
    let mut output = DummyOutput::new(100, 80);
    let scene = shell_scene();
    let mut art = ShellArtState::scene();

    let first = scene_art_element(&mut art, &scene, unscaled_grid());
    output.render(0, &[first]);

    let second = scene_art_element(&mut art, &scene, unscaled_grid());
    let damage = output.render(1, &[second]);
    assert!(
        damage.is_none(),
        "an unchanged scene must produce no damage: {damage:?}"
    );
}

#[test]
fn a_changed_element_repaints_only_its_own_region() {
    let mut output = DummyOutput::new(100, 80);
    let scene = shell_scene();
    let mut art = ShellArtState::scene();

    let first = scene_art_element(&mut art, &scene, unscaled_grid());
    output.render(0, &[first]);

    let mut hovered = scene;
    hovered[1].rgba = [44, 74, 50, 255];
    let second = scene_art_element(&mut art, &hovered, unscaled_grid());
    let damage = output
        .render(1, &[second])
        .expect("a recolored element must repaint");
    let changed = device_box(&hovered[1], unscaled_grid());
    assert!(!damage.is_empty());
    for rectangle in damage {
        assert!(
            changed.contains_rect(rectangle),
            "damage {rectangle:?} must stay inside the changed element {changed:?}"
        );
    }
}

#[test]
fn smithay_damage_tracks_old_and_new_cursor_positions() {
    let cursor = anti_aliased_cursor(10);
    let mut art = ShellArtState::cursor();
    let mut output = DummyOutput::new(100, 80);

    let first = cursor_art_element(&mut art, point(10.0, 10.0), &cursor, unscaled_grid());
    assert_eq!(
        output.render(0, &[first]),
        Some(vec![Rectangle::from_size((100, 80).into())])
    );

    let moved = cursor_art_element(&mut art, point(20.0, 10.0), &cursor, unscaled_grid());
    let damage = output
        .render(1, &[moved])
        .expect("moving the cursor damages output");
    assert!(
        damage.iter().any(|rect| rect.contains((10, 10))),
        "the pixel the arrow left must be repainted: {damage:?}"
    );
    assert!(
        damage.iter().any(|rect| rect.contains((20, 10))),
        "the pixel the arrow moved onto must be repainted: {damage:?}"
    );
}

/// Guards against emitting one element per anti-aliased cursor run (~100 runs), which caused 100
/// scanout buffer allocations and cursor-plane FB exports per frame and ~200 damage rects per 1px
/// pointer move.
#[test]
fn a_moving_cursor_costs_one_element_and_a_handful_of_rectangles() {
    let cursor = anti_aliased_cursor(27);
    assert!(
        cursor.len() >= 50,
        "this test is only meaningful for an arrow of many runs, not {}",
        cursor.len()
    );
    let mut art = ShellArtState::cursor();
    let mut output = DummyOutput::new(100, 80);

    for step in 0..4 {
        let element = cursor_art_element(
            &mut art,
            point(20.0 + f64::from(step), 20.0),
            &cursor,
            unscaled_grid(),
        );
        let damage = output
            .render(step as usize, &[element])
            .expect("moving the cursor damages output");
        // The first frame has no history to compare against and repaints
        // the whole display; every one after it repaints the arrow's two
        // places and nothing else.
        if step > 0 {
            assert!(
                damage.len() <= 4,
                "a one-pixel pointer move reported {} damage rectangles: {damage:?}",
                damage.len()
            );
        }
    }
}

#[test]
fn the_shell_hands_the_renderer_one_element_for_each_piece_of_art() {
    let grid = unscaled_grid();
    let mut cursor_art = ShellArtState::cursor();
    let mut scene_art = ShellArtState::scene();
    let mut background_art = ShellArtState::scene();
    let cursor = anti_aliased_cursor(27);
    let scene = shell_scene();
    let mut budget = MAX_OCCLUDING_RUNS;
    cursor_art.refresh_cursor(point(20.0, 20.0), grid, &cursor);
    scene_art.refresh_recomposed(&scene, grid);
    background_art.refresh_recomposed(&scene, grid);
    let elements = [
        cursor_art.element(grid, &mut budget),
        scene_art.element(grid, &mut budget),
        background_art.element(grid, &mut budget),
    ];
    assert_eq!(elements.len(), 3);
    // Elements the renderer must keep apart, so that changing one never
    // repaints another.
    assert_ne!(elements[0].id(), elements[1].id());
    assert_ne!(elements[1].id(), elements[2].id());
    assert_ne!(elements[0].id(), elements[2].id());
}

/// Blank composed roles still span the full output and block client overlay planes and direct
/// scanout (`frames_overlay_planed`/`frames_scanned_out` stayed 0 while `frames_cursor_planed`
/// succeeded); retained-texture roles also force transparent-pixel blending over all frame damage.
#[test]
fn a_role_holding_nothing_is_not_offered_to_a_display() {
    let grid = unscaled_grid();
    let output = Rectangle::from_size((grid.device_width, grid.device_height).into());
    let mut art = ShellArtState::scene();
    art.refresh_recomposed(&[], grid);
    assert!(!art.draws_anything());
    let mut budget = MAX_OCCLUDING_RUNS;
    assert!(
        shell_art_element(&art, grid, &mut budget).is_none(),
        "a role with no runs and no images on it has nothing to hand a display"
    );
    assert_eq!(
        art.element(grid, &mut budget).geometry(1.0.into()),
        output,
        "a composed element covers its whole output whether or not it holds art"
    );
    art.refresh_recomposed(&shell_scene(), grid);
    assert!(art.draws_anything());
    let mut budget = MAX_OCCLUDING_RUNS;
    assert_eq!(
        shell_art_element(&art, grid, &mut budget)
            .expect("a role with runs on it is handed to its display")
            .geometry(1.0.into()),
        output
    );
}

#[test]
fn a_role_holding_only_an_image_is_still_offered() {
    let grid = unscaled_grid();
    let mut art = ShellArtState::scene();
    art.refresh_recomposed_with_rasters(
        &[],
        &[raster(rect(3, 4, 1, 1), 0, [10, 20, 30, 255])],
        grid,
    );
    assert!(art.draws_anything());
    let mut budget = MAX_OCCLUDING_RUNS;
    assert!(
        shell_art_element(&art, grid, &mut budget).is_some(),
        "a role holding an image has something to draw"
    );
}

#[test]
fn a_pointer_leaving_a_display_erases_the_arrow_it_drew() {
    let grid = unscaled_grid();
    let cursor = anti_aliased_cursor(10);
    let mut art = ShellArtState::cursor();
    let drawn = cursor_art_element(&mut art, point(20.0, 20.0), &cursor, grid).current_commit();
    let gone = cursor_art_element(&mut art, point(-5.0, 20.0), &cursor, grid);
    assert_ne!(
        gone.current_commit(),
        drawn,
        "leaving the display must damage the arrow's last place"
    );
    assert!(
        !gone.damage_since(1.0.into(), Some(drawn)).is_empty(),
        "the pixels the arrow occupied must be repainted"
    );
}

/// Tests inspect offered cursor-plane memory and geometry before drawing; `draw` here exercises the
/// display's fallback rendering path.
impl RenderElement<DummyRenderer> for CursorPlaneRenderElement<()> {
    fn draw(
        &self,
        _frame: &mut DummyFrame,
        _src: Rectangle<f64, smithay::utils::Buffer>,
        _dst: Rectangle<i32, smithay::utils::Physical>,
        _damage: &[Rectangle<i32, smithay::utils::Physical>],
        _opaque_regions: &[Rectangle<i32, smithay::utils::Physical>],
    ) -> Result<(), smithay::backend::renderer::test::DummyError> {
        Ok(())
    }

    fn underlying_storage(
        &self,
        _renderer: &mut DummyRenderer,
    ) -> Option<smithay::backend::renderer::element::UnderlyingStorage<'_>> {
        Some(self.plane_memory())
    }
}

/// Mirrors Smithay's silent cursor-plane checks (`try_assign_cursor_plane` /
/// `copy_element_to_cursor_bo`).
fn plane_would_take(
    element: &impl RenderElement<DummyRenderer>,
    plane: SmithaySize<i32, smithay::utils::Physical>,
) -> Result<(), String> {
    let geometry = element.geometry(1.0.into());
    let source = element.src();
    if element.kind() != Kind::Cursor {
        return Err(format!("its kind is {:?}", element.kind()));
    }
    if geometry.size.w > plane.w || geometry.size.h > plane.h {
        return Err(format!("{:?} is larger than {plane:?}", geometry.size));
    }
    if source.loc != (0.0, 0.0).into() {
        return Err(format!("its source starts at {:?}", source.loc));
    }
    if source.size != (f64::from(geometry.size.w), f64::from(geometry.size.h)).into() {
        return Err(format!(
            "{:?} of source is drawn into {:?} of display",
            source.size, geometry.size
        ));
    }
    if element.transform() != Transform::Normal {
        return Err(format!("it is transformed {:?}", element.transform()));
    }
    match element.underlying_storage(&mut DummyRenderer) {
        Some(smithay::backend::renderer::element::UnderlyingStorage::Memory(memory)) => {
            // Asserts `Fourcc::Argb8888` directly rather than the constant under test: Smithay
            // allocates cursor-plane buffers as `DrmFourcc::Argb8888` (BGRA in memory) and rejects
            // any other layout.
            if memory.format() != smithay::backend::allocator::Fourcc::Argb8888 {
                return Err(format!("its memory is laid out as {:?}", memory.format()));
            }
            if memory.size() != (geometry.size.w, geometry.size.h).into() {
                return Err(format!(
                    "{:?} of memory stands in {:?} of display",
                    memory.size(),
                    geometry.size
                ));
            }
            if memory.stride() != geometry.size.w * 4 {
                return Err(format!("its rows are {} bytes apart", memory.stride()));
            }
        }
        Some(_) => return Err("it offers a buffer no cursor plane can copy".to_owned()),
        None => return Err("it offers no memory to copy".to_owned()),
    }
    Ok(())
}

/// The tightest plane a composed pointer has to fit: the smallest buffer a
/// DRM driver may report for a cursor, which is what a display that states no
/// size of its own is taken to hold.
fn test_cursor_plane() -> SmithaySize<i32, smithay::utils::Physical> {
    SmithaySize::from((64, 64))
}

/// Reference software-blends cursor spans back-to-front in output pixels using the repo's RGBA byte
/// order.
fn cursor_drawn_by_spans(
    pointer: Point,
    cursor: &[CursorSpan],
    grid: crate::scene::OutputGrid,
) -> Vec<u8> {
    let stride = grid.device_width as usize * 4;
    let mut pixels = vec![0_u8; stride * grid.device_height as usize];
    for rectangle in crate::scene::cursor_rects(pointer, grid, cursor)
        .into_iter()
        .rev()
    {
        for y in rectangle.y..rectangle.y + rectangle.height {
            for x in rectangle.x..rectangle.x + rectangle.width {
                let offset = y as usize * stride + x as usize * 4;
                let destination = &mut pixels[offset..offset + 4];
                let inverse = u16::from(255 - rectangle.rgba[3]);
                for (channel, source) in destination.iter_mut().zip(rectangle.rgba) {
                    *channel =
                        (u16::from(source) + (u16::from(*channel) * inverse + 127) / 255) as u8;
                }
            }
        }
    }
    pixels
}

#[track_caller]
fn composed_cursor_plane(
    grid: crate::scene::OutputGrid,
    cursor: &[CursorSpan],
) -> CursorPlaneState<()> {
    let mut plane = CursorPlaneState::<()>::on_plane(test_cursor_plane());
    assert!(
        plane.refresh_composition(grid, cursor),
        "an arrow that fits the plane must be composed for it"
    );
    plane
}

#[track_caller]
fn fit_identity_element(
    element: CursorPlaneRenderElement<()>,
    grid: crate::scene::OutputGrid,
) -> impl RenderElement<DummyRenderer> {
    let reference = Rectangle::from_size((grid.device_width, grid.device_height).into());
    let cropped = smithay::backend::renderer::element::utils::CropRenderElement::from_element(
        element, 1.0, reference,
    )
    .expect("an element inside its display is not cropped away");
    smithay::backend::renderer::element::utils::constrain_render_elements(
        [cropped],
        (0, 0),
        reference,
        reference,
        smithay::backend::renderer::element::utils::ConstrainScaleBehavior::Fit,
        smithay::backend::renderer::element::utils::ConstrainAlign::CENTER,
        1.0,
    )
    .next()
    .expect("an unmirrored display keeps its own elements")
}

/// Verifies every requirement Smithay silently checks before promoting the composed cursor to a
/// hardware cursor plane instead of falling back to batched spans.
#[test]
fn a_composed_pointer_is_the_element_a_cursor_plane_takes() {
    let grid = unscaled_grid();
    let plane = composed_cursor_plane(grid, &anti_aliased_cursor(21));
    let element = plane
        .element(point(20.0, 20.0), grid)
        .expect("a pointer on this display composes an element");
    if let Err(reason) = plane_would_take(&element, test_cursor_plane()) {
        panic!("no display would put this pointer on its cursor plane: {reason}");
    }
}

/// Every display wraps elements to fit its connector before Smithay sees them; verifies an upright,
/// unmirrored identity fit preserves cursor-plane eligibility.
#[test]
fn the_fitting_every_display_applies_keeps_the_pointer_on_its_plane() {
    let grid = unscaled_grid();
    let plane = composed_cursor_plane(grid, &anti_aliased_cursor(21));
    let element = plane
        .element(point(20.0, 20.0), grid)
        .expect("a pointer on this display composes an element");
    let fitted = fit_identity_element(element, grid);
    if let Err(reason) = plane_would_take(&fitted, test_cursor_plane()) {
        panic!("this display's own fitting took the pointer off its plane: {reason}");
    }
}

/// Everything a display reads off an element before it puts that element's
/// buffer on a plane.
///
/// `element_config` and `try_assign_plane` in
/// `third-party/smithay/src/backend/drm/compositor/mod.rs` read exactly these:
/// which element this is, whether it names itself a cursor, the part of its
/// buffer to show, where on the display to show it, how the buffer is turned,
/// how far it is faded, and the buffer itself. A buffer in memory can never
/// reach a primary or overlay plane — `ScanoutBuffer::from_underlying_storage`
/// answers `None` for one — but what a plane is offered and what a plane
/// accepts are separate questions, and this one is about the offer.
#[allow(clippy::type_complexity)]
fn answers_a_plane_reads(
    element: &impl RenderElement<DummyRenderer>,
) -> (
    smithay::backend::renderer::element::Id,
    Kind,
    Rectangle<f64, smithay::utils::Buffer>,
    Rectangle<i32, smithay::utils::Physical>,
    Transform,
    f32,
    Option<(
        smithay::backend::allocator::Fourcc,
        SmithaySize<i32, smithay::utils::Buffer>,
        i32,
    )>,
) {
    let storage = match element.underlying_storage(&mut DummyRenderer) {
        Some(smithay::backend::renderer::element::UnderlyingStorage::Memory(memory)) => {
            Some((memory.format(), memory.size(), memory.stride()))
        }
        // Tests have no live client for Wayland buffers, so non-memory storage returns a `(-1, -1)`
        // sentinel to detect if fitting stripped the backing storage.
        Some(_) => Some((
            smithay::backend::allocator::Fourcc::Argb8888,
            SmithaySize::from((-1, -1)),
            -1,
        )),
        None => None,
    };
    (
        element.id().clone(),
        element.kind(),
        element.src(),
        element.geometry(1.0.into()),
        element.transform(),
        element.alpha(),
        storage,
    )
}

/// Because every display runs `constrain_render_elements` (crop, rescale, relocate, crop), proves
/// identity fitting forwards plane properties unchanged with scale=1 and zero offset.
#[test]
fn an_upright_displays_own_fitting_changes_nothing_a_plane_reads() {
    let grid = unscaled_grid();
    let plane = composed_cursor_plane(grid, &anti_aliased_cursor(21));
    // Away from the origin in both axes, so a fitting that moved or rescaled
    // anything would show up in the geometry as well as in the source.
    let element = plane
        .element(point(37.0, 51.0), grid)
        .expect("a pointer on this display composes an element");
    let before = answers_a_plane_reads(&element);
    assert!(
        before.6.is_some(),
        "this element has to offer a buffer, or the comparison proves nothing"
    );
    let fitted = fit_identity_element(element, grid);
    assert_eq!(
        answers_a_plane_reads(&fitted),
        before,
        "an identity fitting must leave a display reading exactly what it \
         would have read without one"
    );
}

#[test]
fn a_planed_pointer_is_the_picture_the_spans_would_have_drawn() {
    let grid = unscaled_grid();
    // Uses distinct per-channel colors (catches byte swaps), negative `dx`/`dy` above/left of
    // hotspot (catches origin placement), and a translucent front span (catches blend order); a
    // grey cursor below its hotspot hides all three.
    let cursor: Vec<CursorSpan> = std::iter::once(CursorSpan {
        dx: -6 * SCENE_UNITS_PER_PIXEL,
        dy: -4 * SCENE_UNITS_PER_PIXEL,
        width: 18 * SCENE_UNITS_PER_PIXEL,
        height: 24 * SCENE_UNITS_PER_PIXEL,
        rgba: [40, 20, 10, 80],
    })
    .chain(anti_aliased_cursor(21).into_iter().map(|span| CursorSpan {
        dx: span.dx - 6 * SCENE_UNITS_PER_PIXEL,
        dy: span.dy - 4 * SCENE_UNITS_PER_PIXEL,
        ..span
    }))
    .enumerate()
    .map(|(index, span)| {
        let alpha = u32::from(span.rgba[3]);
        // Premultiplied, so no channel may exceed the coverage it is
        // multiplied by, exactly as a generation states its own.
        let covered = |value: u32| ((alpha * value) / 255) as u8;
        CursorSpan {
            rgba: [
                covered(230 - (index % 40) as u32),
                covered(150 + (index % 50) as u32),
                covered(40 + (index % 60) as u32),
                span.rgba[3],
            ],
            ..span
        }
    })
    .collect();
    let pointer = point(30.0, 24.0);
    let plane = composed_cursor_plane(grid, &cursor);
    let element = plane.element(pointer, grid).expect("a composed pointer");
    let geometry = element.geometry(1.0.into());
    let composed = plane.composed_pixels().expect("composed pixels");
    let drawn = cursor_drawn_by_spans(pointer, &cursor, grid);
    let stride = grid.device_width as usize * 4;
    let mut covered = 0;
    for y in 0..geometry.size.h {
        for x in 0..geometry.size.w {
            let here = (y * geometry.size.w + x) as usize * 4;
            let there = (geometry.loc.y + y) as usize * stride + (geometry.loc.x + x) as usize * 4;
            // Cursor-plane buffer bytes are BGRA while the reference frame pixels are RGBA.
            let planed = [
                composed[here + 2],
                composed[here + 1],
                composed[here],
                composed[here + 3],
            ];
            assert_eq!(
                planed,
                drawn[there..there + 4],
                "the planed arrow differs from the drawn one at ({x}, {y})"
            );
            covered += usize::from(planed[3] > 0);
        }
    }
    assert!(
        covered > 100,
        "this test is only meaningful for an arrow that covers the image, not {covered} pixels"
    );
    let outside = drawn
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(index, pixel)| {
            let (x, y) = (
                (index % grid.device_width as usize) as i32,
                (index / grid.device_width as usize) as i32,
            );
            pixel[3] > 0 && !geometry.contains((x, y))
        })
        .count();
    assert_eq!(
        outside, 0,
        "{outside} pixels of the arrow fell outside the image"
    );
}

/// Moving the pointer must not recompose so the display can reposition its existing cursor-plane
/// buffer instead of re-rendering.
#[test]
fn moving_the_pointer_composes_nothing_again() {
    let grid = unscaled_grid();
    let cursor = anti_aliased_cursor(21);
    let mut plane = composed_cursor_plane(grid, &cursor);
    let standing = plane.element(point(20.0, 20.0), grid).expect("a pointer");
    assert!(plane.refresh_composition(grid, &cursor));
    let moved = plane.element(point(23.0, 25.0), grid).expect("a pointer");
    assert_eq!(
        moved.current_commit(),
        standing.current_commit(),
        "a pointer that only moved must not report other pixels"
    );
    assert_eq!(
        moved.geometry(1.0.into()).loc - standing.geometry(1.0.into()).loc,
        (3, 5).into(),
        "the composed arrow travels with the pointer"
    );
    assert!(
        moved
            .damage_since(1.0.into(), Some(standing.current_commit()))
            .is_empty(),
        "a pointer that only moved must repaint nothing of itself"
    );

    assert!(plane.refresh_composition(grid, &anti_aliased_cursor(15)));
    let changed = plane.element(point(23.0, 25.0), grid).expect("a pointer");
    assert_ne!(
        changed.current_commit(),
        moved.current_commit(),
        "a changed cursor must replace what the display is holding"
    );
}

#[test]
fn a_pointer_no_plane_can_take_stays_with_the_shell_art() {
    let grid = unscaled_grid();
    let mut small = CursorPlaneState::<()>::on_plane(SmithaySize::from((16, 16)));
    assert!(
        !small.refresh_composition(grid, &anti_aliased_cursor(21)),
        "an arrow larger than the plane must not be composed for it"
    );
    assert!(small.element(point(20.0, 20.0), grid).is_none());

    let mut planeless = CursorPlaneState::<()>::composited();
    assert!(
        !planeless.refresh_composition(grid, &anti_aliased_cursor(21)),
        "a display with no cursor plane composes no image for one"
    );
    assert!(planeless.element(point(20.0, 20.0), grid).is_none());

    let plane = composed_cursor_plane(grid, &anti_aliased_cursor(21));
    assert!(plane.element(point(-5.0, 20.0), grid).is_none());
}

#[test]
fn hardware_cursor_plane_applies_output_lut_and_hits_cache_on_pointer_motion() {
    use crate::compositor::rendering::cursor_lut::{CursorLutCache, OutputCursorColor};
    use crate::desktop_protocol::{OutputColorDeclaration, PhysicalOutputTarget};
    use seeddesk_core::color::{
        AlphaMode, ColorMatrix, SdrImageDescription, SdrPrimaries, SdrTransfer, MATRIX_SCALE,
    };

    let grid = unscaled_grid();
    let red_cursor = vec![CursorSpan {
        dx: 0,
        dy: 0,
        width: 8 * SCENE_UNITS_PER_PIXEL,
        height: 8 * SCENE_UNITS_PER_PIXEL,
        rgba: [240, 20, 10, 255],
    }];

    let baseline_plane = composed_cursor_plane(grid, &red_cursor);
    let baseline_bytes = baseline_plane.composed_pixels().unwrap().to_vec();
    assert_eq!(&baseline_bytes[0..4], &[10, 20, 240, 255]); // B=10, G=20, R=240, A=255

    let mut lut_plane = CursorPlaneState::<()>::on_plane(test_cursor_plane());
    let mut cache = CursorLutCache::new();
    let identity_color = OutputCursorColor {
        alpha_mode: AlphaMode::Premultiplied,
        ..OutputCursorColor::identity()
    };
    assert!(lut_plane.refresh_composition_with_lut(
        grid,
        &red_cursor,
        point(10.0, 10.0),
        &mut cache,
        &identity_color,
    ));
    assert_eq!(
        lut_plane.composed_pixels().unwrap(),
        baseline_bytes.as_slice()
    );
    assert_eq!(cache.cache_misses(), 1);
    assert_eq!(cache.identity_bypasses(), 1);
    let commit_after_identity = lut_plane.commit_counter();

    for step in 1..=10 {
        let pos = point(10.0 + f64::from(step) * 15.0, 20.0 + f64::from(step) * 5.0);
        assert!(lut_plane.refresh_composition_with_lut(
            grid,
            &red_cursor,
            pos,
            &mut cache,
            &identity_color,
        ));
        assert_eq!(lut_plane.commit_counter(), commit_after_identity);
    }
    assert_eq!(cache.cache_hits(), 10);
    assert_eq!(cache.cache_misses(), 1);

    let swap_rb_decl = OutputColorDeclaration {
        target: PhysicalOutputTarget {
            name: "DP-1".to_owned(),
            incarnation: 1,
            capability_revision: 1,
            monitor_fingerprint: None,
        },
        encoding: SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24),
        linear_adjustment: ColorMatrix::new([
            [0, 0, MATRIX_SCALE],
            [0, MATRIX_SCALE, 0],
            [MATRIX_SCALE, 0, 0],
        ])
        .unwrap(),
        calibration: None,
        profile: None,
    };
    let transformed_color =
        OutputCursorColor::from_output_color_declaration(&swap_rb_decl, AlphaMode::Premultiplied)
            .unwrap();
    assert!(!transformed_color.is_identity());
    assert!(lut_plane.refresh_composition_with_lut(
        grid,
        &red_cursor,
        point(100.0, 100.0),
        &mut cache,
        &transformed_color,
    ));
    let commit_after_lut = lut_plane.commit_counter();
    assert_ne!(commit_after_lut, commit_after_identity);
    let px = &lut_plane.composed_pixels().unwrap()[0..4];
    assert!(
        px[0] > 220 && px[2] < 30 && px[3] == 255,
        "expected R<->B swapped BGRA cursor pixel, got {px:?}"
    );
    assert_eq!(cache.cache_misses(), 2);

    assert!(lut_plane.refresh_composition_with_lut(
        grid,
        &red_cursor,
        point(240.0, 180.0),
        &mut cache,
        &transformed_color,
    ));
    assert_eq!(lut_plane.commit_counter(), commit_after_lut);
    assert_eq!(cache.cache_hits(), 11);

    cache.invalidate();
    assert!(lut_plane.refresh_composition_with_lut(
        grid,
        &red_cursor,
        point(240.0, 180.0),
        &mut cache,
        &transformed_color,
    ));
    assert_eq!(cache.cache_misses(), 3);
}

const LEFT_OUTPUT: Rect = Rect {
    x: 0,
    y: 0,
    width: 1920,
    height: 1080,
};
const RIGHT_OUTPUT: Rect = Rect {
    x: 1920,
    y: 0,
    width: 1920,
    height: 1080,
};

fn point(x: f64, y: f64) -> Point {
    Point { x, y }
}

#[test]
fn native_idle_inhibit_visibility_requires_some_uncovered_surface_area() {
    let window = rect(10, 20, 100, 80);
    assert!(!rectangle_is_fully_covered(window, &[]));
    assert!(rectangle_is_fully_covered(window, &[window]));
    assert!(!rectangle_is_fully_covered(
        window,
        &[Rect {
            width: 99,
            ..window
        }]
    ));
    assert!(rectangle_is_fully_covered(
        window,
        &[
            Rect {
                width: 50,
                ..window
            },
            Rect {
                x: 60,
                width: 50,
                ..window
            },
        ]
    ));
    assert!(!rectangle_is_fully_covered(
        window,
        &[
            Rect {
                width: 50,
                height: 39,
                ..window
            },
            Rect {
                x: 60,
                width: 50,
                height: 39,
                ..window
            },
        ]
    ));
}

fn element(rectangle: Rect) -> SolidSceneElement {
    solid(rectangle, [26, 32, 26, 255], true)
}

fn raster(rectangle: Rect, solid_elements_before: u32, rgba: [u8; 4]) -> RasterSceneElement {
    assert_eq!((rectangle.width, rectangle.height), (1, 1));
    let pixels = Arc::<[u8]>::from(rgba);
    RasterSceneElement {
        solid_elements_before,
        rectangle: SceneRect::from_logical(rectangle),
        image: Arc::new(RasterImage {
            id: raster_image_identity(1, 1, &pixels),
            width: 1,
            height: 1,
            pixels,
        }),
        pointer_opaque: false,
    }
}

/// A row of `count` separate elements starting at `top`, each its own
/// place in the list, which is what a line of anti-aliased text is.
fn stacked_elements(top: i32, count: i32) -> Vec<SolidSceneElement> {
    (0..count)
        .map(|row| element(rect(0, top + row, 10, 1)))
        .collect()
}

fn damaged(art: &ShellArtState) -> Vec<(i32, i32)> {
    let mut regions = art
        .changed
        .as_slice()
        .iter()
        .map(|region| (region.loc.y, region.size.h))
        .collect::<Vec<_>>();
    regions.sort_unstable();
    regions
}

/// Aligning from the tail bounds damage to the front change instead of shifting ~20,000 trailing
/// runs by index per pointer step and forcing ~10,000 fill repaints in the Start menu.
#[test]
fn a_composition_that_grew_at_its_front_repaints_only_the_front() {
    let grid = unscaled_grid();
    let mut art = ShellArtState::scene();
    let mut resting = stacked_elements(0, 2);
    resting.extend(stacked_elements(20, 40));
    art.refresh_recomposed(&resting, grid);

    let mut grown = stacked_elements(0, 3);
    grown.extend(stacked_elements(20, 40));
    art.refresh_recomposed(&grown, grid);
    assert_eq!(
        damaged(&art),
        vec![(2, 1)],
        "only the element the front gained may be repainted"
    );

    art.refresh_recomposed(&resting, grid);
    assert_eq!(damaged(&art), vec![(2, 1)]);
}

/// Prefix/suffix alignment only strips matching ends, so changes at both ends repaint everything in
/// between because two ends cannot absorb three regions.
#[test]
fn a_composition_that_changed_in_the_middle_repaints_the_middle() {
    let grid = unscaled_grid();
    let mut art = ShellArtState::scene();
    let resting = stacked_elements(0, 6);
    art.refresh_recomposed(&resting, grid);

    let mut moved = resting.clone();
    moved[3] = element(rect(0, 40, 10, 1));
    art.refresh_recomposed(&moved, grid);
    assert_eq!(
        damaged(&art),
        vec![(3, 1), (40, 1)],
        "a run that moved damages where it was and where it went"
    );

    let mut both_ends = resting.clone();
    both_ends[0] = element(rect(0, 50, 10, 1));
    both_ends.push(element(rect(0, 60, 10, 1)));
    art.refresh_recomposed(&resting, grid);
    art.refresh_recomposed(&both_ends, grid);
    let damage = damaged(&art);
    assert!(
        damage.contains(&(50, 1)) && damage.contains(&(60, 1)) && damage.contains(&(0, 1)),
        "a change at each end repaints everything between them: {damage:?}"
    );
}

/// Every frame calls `refresh`; matching composition revision and grid keep the unchanged path
/// O(1).
#[test]
fn a_display_handed_the_composition_it_holds_recomposes_nothing() {
    let grid = unscaled_grid();
    let mut art = ShellArtState::scene();
    art.refresh(&stacked_elements(0, 4), &[], 7, grid);
    let standing = art.runs.clone();
    // Advancing this is what tells the renderer the element changed, so
    // it is what a frame that composed nothing must leave alone.
    let commit = |art: &ShellArtState| art.damage.snapshot().current_commit();
    let held = commit(&art);

    // The same revision names the same composition, so what is passed
    // beside it is not looked at — which is exactly the work being saved.
    art.refresh(&stacked_elements(30, 9), &[], 7, grid);
    assert_eq!(art.runs, standing, "a held composition is not recomposed");
    assert_eq!(commit(&art), held, "and nothing is reported damaged");

    art.refresh(&stacked_elements(30, 9), &[], 8, grid);
    assert_eq!(art.runs.len(), 9);
    assert_ne!(commit(&art), held);

    let scaled = crate::scene::OutputGrid {
        scale_percent: 200,
        device_width: 200,
        device_height: 160,
        ..grid
    };
    let placed = commit(&art);
    art.refresh(&stacked_elements(30, 9), &[], 8, scaled);
    assert_ne!(
        commit(&art),
        placed,
        "a display that rescaled must place the same composition again"
    );
}

/// Separate `ShellArtState` instances keep shell repaints from damaging the static desktop
/// background behind unmoved windows.
#[test]
fn the_two_compositions_are_drawn_by_art_of_their_own() {
    let grid = unscaled_grid();
    let over = vec![element(rect(0, 0, 100, 10))];
    let under = vec![SolidSceneElement {
        pointer_opaque: false,
        ..element(rect(0, 40, 20, 20))
    }];
    let mut scene_art = ShellArtState::scene();
    let mut background_art = ShellArtState::scene();
    scene_art.refresh_recomposed(&over, grid);
    background_art.refresh_recomposed(&under, grid);
    let drawn = |art: &ShellArtState| {
        art.runs
            .iter()
            .map(|run| (run.rectangle.loc.y, run.rectangle.size.h))
            .collect::<Vec<_>>()
    };
    assert_eq!(drawn(&scene_art), vec![(0, 10)]);
    assert_eq!(drawn(&background_art), vec![(40, 20)]);
    scene_art.refresh_recomposed(&[], grid);
    assert_eq!(drawn(&background_art), vec![(40, 20)]);
}

/// Placed inside the left display at non-zero origin `(400, 300)` so origin-confusion bugs cannot
/// pass by coincidence.
const CONSTRAINED_WINDOW: Rect = Rect {
    x: 400,
    y: 300,
    width: 600,
    height: 400,
};

fn constrained_window_origin() -> SmithayPoint<i32, Logical> {
    SmithayPoint::from((CONSTRAINED_WINDOW.x, CONSTRAINED_WINDOW.y))
}

fn region(rects: Vec<(RectangleKind, SmithayRectangle<i32, Logical>)>) -> RegionAttributes {
    RegionAttributes {
        rects: rects.into(),
    }
}

fn surface_rectangle(x: i32, y: i32, width: i32, height: i32) -> SmithayRectangle<i32, Logical> {
    SmithayRectangle::new(
        SmithayPoint::from((x, y)),
        SmithaySize::from((width, height)),
    )
}

fn constrained_region(attributes: Option<&RegionAttributes>, scale: f64) -> PointerRegion {
    pointer_constraint_region(
        attributes,
        constrained_window_origin(),
        CONSTRAINED_WINDOW,
        scale,
    )
}

fn add_region(x: i32, y: i32, width: i32, height: i32) -> RegionAttributes {
    region(vec![(
        RectangleKind::Add,
        surface_rectangle(x, y, width, height),
    )])
}

#[test]
fn a_client_that_named_no_region_is_asking_for_its_own_window() {
    let held = constrained_region(None, 1.0);

    assert!(held.contains(point(400.0, 300.0)));
    assert!(held.contains(point(999.0, 699.0)));
    assert!(!held.contains(point(399.0, 300.0)));
    assert!(!held.contains(point(1000.0, 699.0)));
}

#[test]
fn a_named_region_is_read_in_the_surface_it_was_named_on() {
    let held = constrained_region(Some(&add_region(10, 20, 100, 50)), 1.0);

    assert!(
        held.contains(point(410.0, 320.0)),
        "the region's own origin stands where the surface's does"
    );
    assert!(!held.contains(point(10.0, 20.0)));
    assert!(!held.contains(point(510.0, 320.0)));
}

#[test]
fn a_region_reaching_past_the_window_is_cut_back_to_the_client_area() {
    // The generation owns everything around a client's own rectangle, so a
    // client cannot confine the pointer onto the chrome drawn there — or
    // onto the rest of the desktop.
    let held = constrained_region(Some(&add_region(-2000, -2000, 8000, 8000)), 1.0);

    assert!(held.contains(point(500.0, 400.0)));
    assert!(!held.contains(point(399.0, 400.0)));
    assert!(!held.contains(point(1000.0, 400.0)));
}

#[test]
fn a_region_a_client_cut_a_hole_in_keeps_the_hole() {
    let held = constrained_region(
        Some(&region(vec![
            (RectangleKind::Add, surface_rectangle(0, 0, 600, 400)),
            (RectangleKind::Subtract, surface_rectangle(100, 0, 100, 400)),
        ])),
        1.0,
    );

    assert!(held.contains(point(490.0, 400.0)));
    assert!(!held.contains(point(550.0, 400.0)));
    assert!(held.contains(point(620.0, 400.0)));
}

#[test]
fn a_region_a_scaled_x11_client_named_is_the_size_that_client_meant() {
    // X11 clients specify confinement regions in X-server device pixels; at 2x scale, failing to
    // divide by scale confines the pointer to twice the intended box.
    let held = constrained_region(Some(&add_region(20, 40, 200, 100)), 2.0);

    assert!(
        held.contains(point(410.0, 320.0)),
        "the region begins ten logical pixels into a surface that named twenty of its own"
    );
    assert!(
        held.contains(point(509.0, 369.0)),
        "and ends a hundred logical pixels along, not two hundred"
    );
    assert!(
        !held.contains(point(560.0, 345.0)),
        "a region read as the desktop's own numbers would reach here"
    );
    assert!(
        !held.contains(point(410.0, 420.0)),
        "and would reach here, a hundred rows down instead of fifty"
    );
}

#[test]
fn an_unscaled_client_names_the_desktops_own_numbers() {
    let scaled = constrained_region(Some(&add_region(10, 20, 100, 50)), 1.0);

    assert!(scaled.contains(point(410.0, 320.0)));
    assert!(scaled.contains(point(509.0, 369.0)));
    assert!(!scaled.contains(point(510.0, 320.0)));
}

#[test]
fn a_released_hold_puts_the_pointer_where_the_client_drew_its_cursor() {
    let origin = SmithayPoint::from((400, 300));

    let unscaled = released_pointer_position(origin, SmithayPoint::from((120.0, 80.0)), 1.0);
    assert_eq!(unscaled, point(520.0, 380.0));

    // At 2x scale, adding unscaled X11 device-pixel coordinates directly to the logical window
    // origin warps the released pointer to twice the offset, often past the window edge or onto
    // another display.
    let scaled = released_pointer_position(origin, SmithayPoint::from((240.0, 160.0)), 2.0);
    assert_eq!(scaled, point(520.0, 380.0));
}

#[test]
fn a_clients_scale_is_never_allowed_to_make_a_place_the_pointer_cannot_go() {
    let origin = SmithayPoint::from((400, 300));
    let hint = SmithayPoint::from((120.0, 80.0));

    for refused in [0.0, -2.0, f64::NAN, f64::INFINITY] {
        let placed = released_pointer_position(origin, hint, refused);
        assert!(
            placed.x.is_finite() && placed.y.is_finite(),
            "a scale of {refused} left the pointer at {placed:?}"
        );
    }
}

#[test]
fn holding_the_pointer_begins_only_where_the_pointer_already_stands() {
    let held = constrained_region(None, 1.0);

    assert!(pointer_constraint_may_be_granted(
        false,
        &held,
        point(500.0, 400.0)
    ));
    assert!(
        !pointer_constraint_may_be_granted(false, &held, point(50.0, 50.0)),
        "granting this would jump the pointer across the desktop to reach the region"
    );
    assert!(
        pointer_constraint_may_be_granted(true, &held, point(50.0, 50.0)),
        "a grant already made is what keeps the pointer in the region, so it survives \
         the pointer being read from outside it"
    );
}

#[test]
fn a_region_with_no_area_in_it_is_never_granted() {
    let empty = constrained_region(Some(&add_region(10, 10, 0, 0)), 1.0);

    assert!(!pointer_constraint_may_be_granted(
        false,
        &empty,
        point(410.0, 310.0)
    ));
    assert!(!pointer_constraint_may_be_granted(
        true,
        &empty,
        point(410.0, 310.0)
    ));
}

#[test]
fn a_region_of_too_many_rectangles_is_never_granted() {
    // One-pixel rectangles along the window's top row, the first of them under
    // the pointer, so only their number decides.
    let strip = |count: usize| {
        region(
            (0..count)
                .map(|index| {
                    let x = i32::try_from(index).expect("a small index");
                    (RectangleKind::Add, surface_rectangle(x, 0, 1, 1))
                })
                .collect(),
        )
    };
    let pointer = point(400.0, 300.0);

    let largest = constrained_region(Some(&strip(POINTER_REGION_RECTS)), 1.0);
    assert!(
        pointer_constraint_may_be_granted(false, &largest, pointer),
        "a region at the limit is granted as before"
    );

    let oversized = constrained_region(Some(&strip(POINTER_REGION_RECTS + 1)), 1.0);
    assert!(oversized.is_empty(), "an oversized region was built");
    assert!(!pointer_constraint_may_be_granted(
        false, &oversized, pointer
    ));
    assert!(
        !pointer_constraint_may_be_granted(true, &oversized, pointer),
        "a granted confinement whose region grew past the limit was kept"
    );
}

/// Guards targeted redraw: pointer motion on one output must not recompose a neighboring output,
/// which would otherwise reprocess thousands of menu glyph elements per raw motion event.
#[test]
fn a_pointer_move_inside_one_output_leaves_its_neighbor_alone() {
    let previous = point(2000.0, 500.0);
    let current = point(2001.0, 501.0);
    assert!(output_shows_pointer_move(RIGHT_OUTPUT, previous, current));
    assert!(!output_shows_pointer_move(LEFT_OUTPUT, previous, current));
}

#[test]
fn a_pointer_crossing_outputs_redraws_the_one_it_left_and_the_one_it_entered() {
    let previous = point(1919.0, 500.0);
    let current = point(1920.0, 500.0);
    assert!(output_shows_pointer_move(LEFT_OUTPUT, previous, current));
    assert!(output_shows_pointer_move(RIGHT_OUTPUT, previous, current));
}

#[test]
fn an_unchanged_scene_changes_no_output() {
    let scene = vec![
        element(rect(10, 1000, 200, 30)),
        element(rect(1930, 1000, 200, 30)),
    ];
    assert!(!output_scene_changed(&scene, &scene, LEFT_OUTPUT));
    assert!(!output_scene_changed(&scene, &scene, RIGHT_OUTPUT));
}

#[test]
fn a_scene_change_reaches_only_the_outputs_its_elements_cover() {
    let bars = vec![
        element(rect(0, 1046, 1920, 34)),
        element(rect(1920, 1046, 1920, 34)),
    ];
    let mut opened = bars.clone();
    opened.push(element(rect(0, 862, 184, 184)));

    assert!(output_scene_changed(&bars, &opened, LEFT_OUTPUT));
    assert!(!output_scene_changed(&bars, &opened, RIGHT_OUTPUT));
}

#[test]
fn an_element_moving_between_outputs_changes_both() {
    let icon = rect(1900, 500, 10, 10);
    let before = vec![element(icon)];
    let after = vec![element(Rect { x: 2000, ..icon })];

    assert!(output_scene_changed(&before, &after, LEFT_OUTPUT));
    assert!(output_scene_changed(&before, &after, RIGHT_OUTPUT));
}

/// A scene that only grows still changes the output: comparing the shared
/// prefix alone would call the longer scene unchanged and leave the added
/// element undrawn.
#[test]
fn an_appended_element_changes_the_output_it_covers() {
    let hovered = rect(6, 900, 172, 30);
    let before = vec![element(hovered)];
    let after = vec![element(hovered), element(Rect { y: 930, ..hovered })];

    assert!(output_scene_changed(&before, &after, LEFT_OUTPUT));
    assert!(output_scene_changed(&after, &before, LEFT_OUTPUT));
}

#[test]
fn a_recolored_element_changes_its_output() {
    let before = vec![element(rect(6, 900, 172, 30))];
    let mut after = before.clone();
    after[0].rgba = [44, 74, 50, 255];

    assert!(output_scene_changed(&before, &after, LEFT_OUTPUT));
    assert!(!output_scene_changed(&before, &after, RIGHT_OUTPUT));
}

fn desktop_grid() -> crate::scene::OutputGrid {
    crate::scene::OutputGrid::unscaled(LEFT_OUTPUT)
}

/// Models a front-to-back bar surface followed by `runs` small glyph-ink elements.
fn text_heavy_scene(runs: usize) -> Vec<SolidSceneElement> {
    let mut scene: Vec<SolidSceneElement> = (0..runs)
        .map(|index| {
            solid(
                rect(
                    8 + (index % 900) as i32 * 2,
                    8 + (index / 900) as i32 * 3,
                    1,
                    2,
                ),
                [238, 238, 238, 255],
                false,
            )
        })
        .collect();
    scene.push(element(rect(0, 0, 1920, 36)));
    scene
}

/// What a frame reports as fill is the damage the renderer handed each
/// draw, which is what separates a frame of thousands of tiny glyph runs
/// from one that repaints a whole 4K display.
#[test]
fn a_draw_is_charged_the_pixels_its_damage_covers() {
    assert_eq!(super::damage_pixels(&[]), 0);
    assert_eq!(super::damage_pixels(&[phys_rect(0, 0, 10, 4)]), 40);
    assert_eq!(
        super::damage_pixels(&[phys_rect(0, 0, 10, 4), phys_rect(80, 60, 3, 3)]),
        49
    );
}

/// Scene elements arrive front-to-back and must paint back-to-front; painting in arrival order
/// buries labels (like the clock) under the bar background.
#[test]
fn shell_art_is_painted_back_to_front() {
    let scene = shell_scene();
    let mut art = ShellArtState::scene();
    let element = scene_art_element(&mut art, &scene, unscaled_grid());
    let painted = element
        .painters_order()
        .map(|run| run.rgba)
        .collect::<Vec<_>>();
    let arriving = scene
        .iter()
        .rev()
        .map(|element| element.rgba)
        .collect::<Vec<_>>();
    assert_eq!(
        painted, arriving,
        "the frontmost run of the scene must be painted last"
    );
}

/// Occlusion cuts every element's geometry and damage against each front opaque region (O(N^2) if
/// glyph runs declared occlusion); glyph runs declare none, and `MAX_OCCLUDING_RUNS` caps real
/// opaque surfaces.
#[test]
fn anti_aliased_shell_art_declares_no_opaque_region() {
    for runs in [1usize, 64, 1024, 8192] {
        let scene = text_heavy_scene(runs);
        let mut art = ShellArtState::scene();
        let element = scene_art_element(&mut art, &scene, desktop_grid());
        assert_eq!(
            element.runs.len(),
            runs + 1,
            "every run of a {runs}-run scene must still be drawn"
        );
        assert_eq!(
            declared_opaque_regions(&element),
            1,
            "a {runs}-run scene must declare the bar's opaque region and no glyph's"
        );
    }
}

#[test]
fn a_shell_surface_still_occludes_what_stands_behind_it() {
    let bar = element(rect(0, 0, 1920, 36));
    let translucent = SolidSceneElement {
        rgba: [26, 32, 26, 200],
        ..bar
    };
    let mut art = ShellArtState::scene();
    let element = scene_art_element(&mut art, &[bar, translucent], desktop_grid());
    assert_eq!(
        declared_opaque_regions(&element),
        1,
        "the opaque surface must declare the region it hides, and the \
         translucent one — which hides nothing — must declare nothing"
    );
}

#[test]
fn a_scene_of_nothing_but_surfaces_still_declares_a_bounded_number_of_regions() {
    let scene = (0..MAX_OCCLUDING_RUNS * 4)
        .map(|index| element(rect(0, index as i32, 1920, 36)))
        .collect::<Vec<_>>();
    let mut art = ShellArtState::scene();
    let element = scene_art_element(&mut art, &scene, desktop_grid());
    assert_eq!(
        element.runs.len(),
        scene.len(),
        "every surface must be drawn"
    );
    assert_eq!(
        declared_opaque_regions(&element),
        MAX_OCCLUDING_RUNS,
        "the frontmost surfaces spend the budget and the rest declare nothing"
    );
}

fn shell_damage(
    art: &mut ShellArtState,
    scene: &[SolidSceneElement],
    grid: crate::scene::OutputGrid,
) -> Vec<Rectangle<i32, smithay::utils::Physical>> {
    let drawn = scene_art_element(art, scene, grid).current_commit();
    let next = scene_art_element(art, scene, grid);
    next.damage_since(1.0.into(), Some(drawn)).to_vec()
}

fn damage_between(
    before: &[SolidSceneElement],
    changed: &[SolidSceneElement],
    grid: crate::scene::OutputGrid,
) -> Vec<Rectangle<i32, smithay::utils::Physical>> {
    let mut art = ShellArtState::scene();
    let drawn = scene_art_element(&mut art, before, grid).current_commit();
    let next = scene_art_element(&mut art, changed, grid);
    next.damage_since(1.0.into(), Some(drawn)).to_vec()
}

#[test]
fn clipping_solid_damage_to_a_raster_preserves_the_uncleared_gap() {
    let before = [element(rect(0, 0, 100, 10)), element(rect(0, 20, 10, 10))];
    let mut changed = before.clone();
    for solid in &mut changed {
        solid.rgba = [0, 160, 0, 255];
    }
    let damage = damage_between(&before, &changed, unscaled_grid());
    assert_eq!(damage.len(), 2);
    let clipped = super::raster_texture_damage(phys_rect(0, 0, 10, 30), (0, 0).into(), &damage);
    assert_eq!(clipped, [phys_rect(0, 0, 10, 10), phys_rect(0, 20, 10, 10)],);
    assert_eq!(super::damage_pixels(&clipped), 200);
}

#[track_caller]
fn device_box(
    element: &SolidSceneElement,
    grid: crate::scene::OutputGrid,
) -> Rectangle<i32, smithay::utils::Physical> {
    let rectangle =
        crate::scene::device_rect(element.rectangle, grid).expect("the element lands here");
    phys_rect(rectangle.x, rectangle.y, rectangle.width, rectangle.height)
}

#[test]
fn a_recoloured_run_reports_one_rectangle() {
    let grid = desktop_grid();
    let scene = shell_scene();
    let mut recoloured = scene.clone();
    recoloured[1].rgba = [44, 74, 50, 255];
    let damage = damage_between(&scene, &recoloured, grid);
    assert_eq!(damage, vec![device_box(&recoloured[1], grid)]);
}

#[test]
fn a_changed_raster_damages_its_box_once() {
    let grid = desktop_grid();
    let rectangle = rect(25, 30, 1, 1);
    let resting = [raster(rectangle, 0, [100, 0, 0, 100])];
    let changed = [raster(rectangle, 0, [0, 160, 0, 160])];
    let mut art = ShellArtState::scene();
    art.refresh_recomposed_with_rasters(&[], &resting, grid);
    art.refresh_recomposed_with_rasters(&[], &changed, grid);

    assert_eq!(
        art.changed.as_slice(),
        &[phys_rect(25, 30, 1, 1)],
        "changing image content in place must repaint that image once"
    );
}

#[test]
fn output_filtering_preserves_a_raster_interleaving_point() {
    let grid = crate::scene::OutputGrid::unscaled(RIGHT_OUTPUT);
    let solids = [
        element(rect(10, 20, 1, 1)),
        element(rect(RIGHT_OUTPUT.x + 30, 20, 1, 1)),
    ];
    // In the complete scene the image follows the first solid. That solid
    // belongs to the other output, so on this output the image must precede
    // the one remaining solid rather than leaving a phantom insertion.
    let rasters = [raster(
        rect(RIGHT_OUTPUT.x + 20, 20, 1, 1),
        1,
        [160, 0, 0, 160],
    )];
    let mut art = ShellArtState::scene();
    art.refresh_recomposed_with_rasters(&solids, &rasters, grid);

    assert_eq!(art.runs.len(), 1);
    assert_eq!(art.rasters.len(), 1);
    assert_eq!(art.rasters[0].solid_runs_before, 0);
}

/// One screen-wide band of the shape the snipping tool's veil lays over
/// what it would not copy: a run whose whole rectangle is most of a
/// display, moved by dragging a selection edge.
fn veil_band(top: i32, height: i32, rgba: [u8; 4]) -> Vec<SolidSceneElement> {
    vec![solid(rect(0, top, 1920, height), rgba, false)]
}

const VEIL_RGBA: [u8; 4] = [0, 0, 0, 112];

#[test]
fn a_run_that_only_moved_repaints_only_what_it_uncovered() {
    let grid = desktop_grid();
    let damage = damage_between(
        &veil_band(500, 580, VEIL_RGBA),
        &veil_band(501, 579, VEIL_RGBA),
        grid,
    );
    assert_eq!(
        damage,
        vec![phys_rect(0, 500, 1920, 1)],
        "a band that gave up one row must repaint one row"
    );
}

#[test]
fn a_run_that_moved_and_changed_colour_repaints_both_of_its_boxes() {
    let grid = desktop_grid();
    let damage = damage_between(
        &veil_band(500, 580, VEIL_RGBA),
        &veil_band(501, 579, [0, 0, 0, 160]),
        grid,
    );
    for band in [phys_rect(0, 500, 1920, 580), phys_rect(0, 501, 1920, 579)] {
        assert!(
            damage.iter().any(|region| region.contains_rect(band)),
            "the recoloured band {band:?} must be repainted: {damage:?}"
        );
    }
}

#[test]
fn a_run_that_moved_clear_of_itself_repaints_both_of_its_boxes() {
    let grid = desktop_grid();
    let damage = damage_between(
        &veil_band(0, 100, VEIL_RGBA),
        &veil_band(500, 100, VEIL_RGBA),
        grid,
    );
    for band in [phys_rect(0, 0, 1920, 100), phys_rect(0, 500, 1920, 100)] {
        assert!(
            damage.iter().any(|region| region.contains_rect(band)),
            "the band at {band:?} must be repainted: {damage:?}"
        );
    }
}

fn covers(rectangle: Rectangle<i32, smithay::utils::Physical>, x: i32, y: i32) -> bool {
    rectangle.loc.x <= x
        && x < rectangle.loc.x + rectangle.size.w
        && rectangle.loc.y <= y
        && y < rectangle.loc.y + rectangle.size.h
}

/// Large enough (`96`) that generated rectangles usually overlap by more than
/// `MIN_SPLIT_RUN_OVERLAP`, exercising split-run damage.
const PROPERTY_REACH: i32 = 96;

seeddesk_proptest::proptest! {
    #[test]
    fn the_bands_around_a_rectangle_are_exactly_the_rest_of_it(
        x in 0i32..PROPERTY_REACH,
        y in 0i32..PROPERTY_REACH,
        width in 1i32..PROPERTY_REACH,
        height in 1i32..PROPERTY_REACH,
        inside_x in 0i32..PROPERTY_REACH,
        inside_y in 0i32..PROPERTY_REACH,
        inside_width in 1i32..PROPERTY_REACH,
        inside_height in 1i32..PROPERTY_REACH,
    ) {
        let rectangle = Rectangle::new((x, y).into(), (width, height).into());
        let candidate =
            Rectangle::new((inside_x, inside_y).into(), (inside_width, inside_height).into());
        // `outside` is only ever handed an intersection, which is what
        // makes the bands around it the rest of the rectangle.
        let Some(inside) = rectangle.intersection(candidate) else {
            return Ok(());
        };
        let bands = super::outside(rectangle, inside);
        for pixel_y in 0..PROPERTY_REACH * 2 {
            for pixel_x in 0..PROPERTY_REACH * 2 {
                let banded = bands.iter().any(|band| covers(*band, pixel_x, pixel_y));
                let rest = covers(rectangle, pixel_x, pixel_y)
                    && !covers(inside, pixel_x, pixel_y);
                proptest::prop_assert_eq!(
                    banded,
                    rest,
                    "({}, {}) is banded {} for {:?} outside {:?}: {:?}",
                    pixel_x,
                    pixel_y,
                    banded,
                    rectangle,
                    inside,
                    bands
                );
            }
        }
    }

    #[test]
    fn a_changed_run_reports_damage_covering_every_pixel_it_repaints(
        before_x in 0i32..PROPERTY_REACH,
        before_y in 0i32..PROPERTY_REACH,
        before_width in 1i32..PROPERTY_REACH,
        before_height in 1i32..PROPERTY_REACH,
        after_x in 0i32..PROPERTY_REACH,
        after_y in 0i32..PROPERTY_REACH,
        after_width in 1i32..PROPERTY_REACH,
        after_height in 1i32..PROPERTY_REACH,
        recoloured in proptest::bool::ANY,
    ) {
        let before = super::ShellRun {
            rectangle: Rectangle::new(
                (before_x, before_y).into(),
                (before_width, before_height).into(),
            ),
            rgba: VEIL_RGBA,
        };
        let after = super::ShellRun {
            rectangle: Rectangle::new(
                (after_x, after_y).into(),
                (after_width, after_height).into(),
            ),
            rgba: if recoloured { [0, 0, 0, 160] } else { VEIL_RGBA },
        };
        let mut changed = super::DamageRegions::default();
        super::add_run_change(&mut changed, before, after);
        for pixel_y in 0..PROPERTY_REACH * 2 {
            for pixel_x in 0..PROPERTY_REACH * 2 {
                let was = covers(before.rectangle, pixel_x, pixel_y).then_some(before.rgba);
                let is = covers(after.rectangle, pixel_x, pixel_y).then_some(after.rgba);
                if was != is {
                    proptest::prop_assert!(
                        changed
                            .as_slice()
                            .iter()
                            .any(|region| covers(*region, pixel_x, pixel_y)),
                        "({pixel_x}, {pixel_y}) changed from {was:?} to {is:?} and is \
                         repainted by none of {:?}",
                        changed.as_slice()
                    );
                }
            }
        }
    }
}

/// Splitting small moved runs creates up to 4 rects instead of 2; keeping small anti-aliased runs
/// unsplit avoids quadrupling rects across ~100 cursor arrow runs.
#[test]
fn a_small_run_that_moved_still_reports_where_it_was_and_where_it_is() {
    let grid = desktop_grid();
    let scene = shell_scene();
    let mut moved = scene.clone();
    moved[0].rectangle = SceneRect::from_logical(rect(5, 7, 20, 10));
    let damage = damage_between(&scene, &moved, grid);
    assert_eq!(
        damage,
        vec![device_box(&scene[0], grid).merge(device_box(&moved[0], grid))],
        "a run this small reports the box it left and the box it took"
    );
}

/// Coalescing vertically stacked glyph runs into one damage rect prevents the renderer from
/// sorting, clearing, and occlusion-cutting per slice.
#[test]
fn runs_stacked_into_one_line_report_one_rectangle() {
    let grid = desktop_grid();
    let line = (0..40)
        .map(|index| solid(rect(100 + index, 200, 1, 12), [200, 200, 200, 255], false))
        .collect::<Vec<_>>();
    let mut lit = line.clone();
    for run in &mut lit {
        run.rgba = [240, 240, 240, 255];
    }
    let damage = damage_between(&line, &lit, grid);
    assert_eq!(
        damage.len(),
        1,
        "forty runs of one line must report one rectangle: {damage:?}"
    );
}

#[test]
fn a_wholly_repainted_scene_reports_a_bounded_damage_that_still_covers_it() {
    let grid = desktop_grid();
    let scattered = (0..MAX_SCENE_DAMAGE_RECTS * 40)
        .map(|index| {
            let index = index as i32;
            solid(
                rect((index * 37) % 1900, (index * 53) % 1000, 3, 2),
                [200, 200, 200, 255],
                false,
            )
        })
        .collect::<Vec<_>>();
    let mut repainted = scattered.clone();
    for run in &mut repainted {
        run.rgba = [10, 10, 10, 255];
    }
    let damage = damage_between(&scattered, &repainted, grid);
    assert!(
        damage.len() <= MAX_SCENE_DAMAGE_RECTS,
        "{} runs must not report more than {MAX_SCENE_DAMAGE_RECTS} rectangles: {}",
        repainted.len(),
        damage.len()
    );
    for run in &repainted {
        let box_of = device_box(run, grid);
        assert!(
            damage.iter().any(|region| region.contains_rect(box_of)),
            "every changed run must lie inside the damage reported for it: {box_of:?}"
        );
    }
}

#[test]
fn an_unchanged_scene_reports_no_damage_at_all() {
    let grid = desktop_grid();
    let scene = shell_scene();
    let mut art = ShellArtState::scene();
    assert!(shell_damage(&mut art, &scene, grid).is_empty());
}

#[derive(Debug, Default)]
struct RecordingFrame {
    painted: Vec<([u8; 4], Rectangle<i32, smithay::utils::Physical>)>,
}

#[derive(Debug)]
struct RecordingRenderer;

impl smithay::backend::renderer::RendererSuper for RecordingRenderer {
    type Error = smithay::backend::renderer::test::DummyError;
    type TextureId = smithay::backend::renderer::test::DummyTexture;
    type Framebuffer<'buffer> = DummyFramebuffer;
    type Frame<'frame, 'buffer>
        = RecordingFrame
    where
        'buffer: 'frame,
        Self: 'frame;
}

impl smithay::backend::renderer::Renderer for RecordingRenderer {
    fn context_id(&self) -> smithay::backend::renderer::ContextId<Self::TextureId> {
        smithay::backend::renderer::Renderer::context_id(&DummyRenderer)
    }

    fn downscale_filter(
        &mut self,
        _filter: smithay::backend::renderer::TextureFilter,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn upscale_filter(
        &mut self,
        _filter: smithay::backend::renderer::TextureFilter,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn set_debug_flags(&mut self, _flags: smithay::backend::renderer::DebugFlags) {}

    fn debug_flags(&self) -> smithay::backend::renderer::DebugFlags {
        smithay::backend::renderer::DebugFlags::empty()
    }

    fn render<'frame, 'buffer>(
        &'frame mut self,
        _target: &'frame mut DummyFramebuffer,
        _size: smithay::utils::Size<i32, smithay::utils::Physical>,
        _transform: Transform,
    ) -> Result<RecordingFrame, Self::Error>
    where
        'buffer: 'frame,
    {
        Ok(RecordingFrame::default())
    }

    fn wait(
        &mut self,
        _sync: &smithay::backend::renderer::sync::SyncPoint,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl smithay::backend::renderer::Frame for RecordingFrame {
    type Error = smithay::backend::renderer::test::DummyError;
    type TextureId = smithay::backend::renderer::test::DummyTexture;

    fn context_id(&self) -> smithay::backend::renderer::ContextId<Self::TextureId> {
        smithay::backend::renderer::Renderer::context_id(&DummyRenderer)
    }

    fn clear(
        &mut self,
        _color: smithay::backend::renderer::Color32F,
        _at: &[Rectangle<i32, smithay::utils::Physical>],
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn draw_solid(
        &mut self,
        dst: Rectangle<i32, smithay::utils::Physical>,
        damage: &[Rectangle<i32, smithay::utils::Physical>],
        color: smithay::backend::renderer::Color32F,
    ) -> Result<(), Self::Error> {
        let rgba = [color.r(), color.g(), color.b(), color.a()]
            .map(|channel| (channel * 255.0).round() as u8);
        for rectangle in damage {
            assert!(
                Rectangle::from_size(dst.size).contains_rect(*rectangle),
                "a batch must place every rectangle inside its destination: \
                 {rectangle:?} in {dst:?}"
            );
            self.painted.push((
                rgba,
                Rectangle::new(rectangle.loc + dst.loc, rectangle.size),
            ));
        }
        Ok(())
    }

    fn render_texture_from_to(
        &mut self,
        _texture: &Self::TextureId,
        _src: Rectangle<f64, smithay::utils::Buffer>,
        _dst: Rectangle<i32, smithay::utils::Physical>,
        _damage: &[Rectangle<i32, smithay::utils::Physical>],
        _opaque_regions: &[Rectangle<i32, smithay::utils::Physical>],
        _src_transform: Transform,
        _alpha: f32,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn transformation(&self) -> Transform {
        Transform::Normal
    }

    fn wait(
        &mut self,
        _sync: &smithay::backend::renderer::sync::SyncPoint,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn finish(self) -> Result<smithay::backend::renderer::sync::SyncPoint, Self::Error> {
        Ok(smithay::backend::renderer::sync::SyncPoint::default())
    }
}

#[track_caller]
fn draw_recorded(
    element: &impl RenderElement<RecordingRenderer>,
    src: Rectangle<f64, smithay::utils::Buffer>,
    dst: Rectangle<i32, smithay::utils::Physical>,
    damage: &[Rectangle<i32, smithay::utils::Physical>],
) -> Vec<([u8; 4], Rectangle<i32, smithay::utils::Physical>)> {
    let mut frame = RecordingFrame::default();
    RenderElement::<RecordingRenderer>::draw(element, &mut frame, src, dst, damage, &[])
        .expect("a recording frame never fails");
    frame.painted
}

#[track_caller]
fn painted_fills(
    scene: &[SolidSceneElement],
    grid: crate::scene::OutputGrid,
) -> Vec<([u8; 4], Rectangle<i32, smithay::utils::Physical>)> {
    painted_fills_with_rasters(scene, &[], grid)
}

#[track_caller]
fn painted_fills_with_rasters(
    scene: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    grid: crate::scene::OutputGrid,
) -> Vec<([u8; 4], Rectangle<i32, smithay::utils::Physical>)> {
    let mut art = ShellArtState::scene();
    let element = scene_art_element_with_rasters(&mut art, scene, rasters, grid);
    let whole = Rectangle::from_size((grid.device_width, grid.device_height).into());
    draw_recorded(&element, element.src(), whole, &[whole])
}

/// Batched same-color runs in a single `draw_solid` must paint only the declared rects without
/// filling gaps or shifting coordinates by the batch bounding box.
#[test]
fn batching_paints_the_runs_the_scene_declared_and_nothing_between_them() {
    let grid = desktop_grid();
    let scene = vec![element(rect(100, 40, 3, 12)), element(rect(400, 500, 5, 5))];
    let painted = painted_fills(&scene, grid);
    let expected = scene
        .iter()
        .rev()
        .map(|run| (run.rgba, device_box(run, grid)))
        .collect::<Vec<_>>();
    assert_eq!(painted, expected);
}

/// Batching must only merge runs adjacent in painter's order; coalescing across a different-colored
/// run in between would paint a bar's background over its label.
#[test]
fn a_run_between_two_of_one_colour_is_still_painted_between_them() {
    let grid = desktop_grid();
    // Front to back, which is the order a generation declares a scene in.
    let scene = vec![
        solid(rect(0, 40, 40, 40), [10, 10, 10, 255], false),
        solid(rect(10, 40, 40, 40), [99, 99, 99, 255], false),
        solid(rect(20, 40, 40, 40), [10, 10, 10, 255], false),
    ];
    let painted = painted_fills(&scene, grid);
    assert_eq!(
        painted.iter().map(|(rgba, _)| *rgba).collect::<Vec<_>>(),
        vec![[10, 10, 10, 255], [99, 99, 99, 255], [10, 10, 10, 255]],
        "the back run must be laid down first and the front one last"
    );
}

#[test]
fn a_raster_is_painted_at_its_exact_place_between_solids() {
    let grid = desktop_grid();
    // Front to back: green solid, red image, blue solid. The display must
    // see the reverse painter's order while the two protocol lists remain
    // separate.
    let scene = vec![
        solid(rect(10, 40, 1, 1), [0, 200, 0, 255], false),
        solid(rect(30, 40, 1, 1), [0, 0, 200, 255], false),
    ];
    let rasters = [raster(rect(20, 40, 1, 1), 1, [200, 0, 0, 255])];
    let painted = painted_fills_with_rasters(&scene, &rasters, grid);

    assert_eq!(
        painted.iter().map(|(rgba, _)| *rgba).collect::<Vec<_>>(),
        vec![[0, 0, 200, 255], [200, 0, 0, 255], [0, 200, 0, 255]]
    );
    assert_eq!(
        painted
            .iter()
            .map(|(_, rectangle)| rectangle.loc.x)
            .collect::<Vec<_>>(),
        vec![30, 20, 10]
    );
}

#[test]
fn a_pointer_opaque_raster_claims_the_pointer() {
    let mut image = raster(rect(20, 30, 1, 1), 0, [200, 0, 0, 255]);
    image.pointer_opaque = true;

    assert!(point_claimed_by_shell(&[], &[image], point(20.5, 30.5)));
}

/// Merges damage rects only when bounding fill does not exceed drawing them separately while within
/// budget.
#[test]
fn distant_changes_stay_apart_while_the_budget_allows_it() {
    let grid = desktop_grid();
    let corners = vec![element(rect(0, 0, 8, 8)), element(rect(1900, 1000, 8, 8))];
    let mut moved = corners.clone();
    for run in &mut moved {
        run.rgba = [1, 2, 3, 255];
    }
    let damage = damage_between(&corners, &moved, grid);
    assert_eq!(damage.len(), 2, "{damage:?}");
}

/// Damage merging can span across earlier rects (e.g., bar label updates), so retained-texture
/// stale regions must stay disjoint: painting an anti-aliased translucent run twice over itself
/// makes it visibly bolder until cleared.
#[test]
fn stale_regions_repaint_every_pixel_they_reach_exactly_once() {
    let overlapping = |regions: &[Rectangle<i32, smithay::utils::Physical>]| {
        regions.iter().enumerate().any(|(index, region)| {
            regions[index + 1..]
                .iter()
                .any(|other| region.overlaps(*other))
        })
    };
    let changed = [
        phys_rect(0, 0, 10, 10),
        phys_rect(100, 0, 10, 10),
        phys_rect(5, 0, 100, 10),
    ];
    let mut regions = super::DamageRegions::default();
    for rectangle in changed {
        regions.add(rectangle);
    }
    assert!(
        overlapping(regions.as_slice()),
        "placing damage by fill alone reaches over what is already there: {:?}",
        regions.as_slice()
    );
    regions.merge_overlaps();
    assert!(
        !overlapping(regions.as_slice()),
        "a repaint has to draw through regions that reach a pixel once: {:?}",
        regions.as_slice()
    );
    for pixel_y in 0..12 {
        for pixel_x in 0..120 {
            if !changed
                .iter()
                .any(|rectangle| covers(*rectangle, pixel_x, pixel_y))
            {
                continue;
            }
            let repaints = regions
                .as_slice()
                .iter()
                .filter(|region| covers(**region, pixel_x, pixel_y))
                .count();
            assert_eq!(
                repaints,
                1,
                "({pixel_x}, {pixel_y}) changed and is repainted {repaints} times: {:?}",
                regions.as_slice()
            );
        }
    }
}

/// GLES clamps negative-origin damage rects onto the texture edge without shrinking their size,
/// extending the clear past the opposite side and leaving a black/transparent band beside opaque
/// bars; stale regions must clip to texture bounds.
#[test]
fn stale_regions_past_a_textures_edge_are_cut_to_it() {
    let size = SmithaySize::<i32, smithay::utils::Physical>::from((120, 40));
    let texture = Rectangle::from_size(size);
    let changed = [
        phys_rect(-30, 10, 70, 20),
        phys_rect(90, 0, 10, 10),
        phys_rect(60, -12, 8, 20),
        phys_rect(110, 30, 25, 25),
        phys_rect(-40, -40, 20, 20),
    ];
    let mut stale = DamageRegions::default();
    for rectangle in changed {
        stale.add(rectangle);
    }
    prepare_texture_repaint_damage(&mut stale, size, false);
    for region in stale.as_slice() {
        assert_eq!(
            region.intersection(texture),
            Some(*region),
            "{region:?} reaches past the {size:?} texture: the renderer would clear it shifted"
        );
    }
    for pixel_y in -50..60 {
        for pixel_x in -50..140 {
            let repaints = stale
                .as_slice()
                .iter()
                .filter(|region| covers(**region, pixel_x, pixel_y))
                .count();
            let owed = covers(texture, pixel_x, pixel_y)
                && changed
                    .iter()
                    .any(|rectangle| covers(*rectangle, pixel_x, pixel_y));
            if owed {
                assert_eq!(
                    repaints,
                    1,
                    "({pixel_x}, {pixel_y}) changed and is repainted {repaints} times: {:?}",
                    stale.as_slice()
                );
            } else if !covers(texture, pixel_x, pixel_y) {
                assert_eq!(
                    repaints,
                    0,
                    "({pixel_x}, {pixel_y}) lies outside the texture: {:?}",
                    stale.as_slice()
                );
            }
        }
    }
}

#[test]
fn fitted_cursor_and_fallback_raster_paint_inside_their_transformed_damage() {
    let grid = unscaled_grid();
    let mut cursor_art = ShellArtState::cursor();
    let cursor = vec![CursorSpan {
        dx: 0,
        dy: 0,
        width: 4 * SCENE_UNITS_PER_PIXEL,
        height: 4 * SCENE_UNITS_PER_PIXEL,
        rgba: [255, 255, 255, 255],
    }];
    for (pointer, expected) in [
        (point(20.0, 10.0), phys_rect(35, 5, 2, 2)),
        (point(40.0, 20.0), phys_rect(45, 10, 2, 2)),
    ] {
        let element = cursor_art_element(&mut cursor_art, pointer, &cursor, grid);
        let reference = Rectangle::from_size((100, 80).into());
        let fitted = smithay::backend::renderer::element::utils::constrain_render_elements(
            [element],
            (0, 0),
            Rectangle::from_size((100, 40).into()),
            reference,
            smithay::backend::renderer::element::utils::ConstrainScaleBehavior::Fit,
            smithay::backend::renderer::element::utils::ConstrainAlign::CENTER,
            1.0,
        )
        .next()
        .unwrap();
        let destination = fitted.geometry(1.0.into());
        let painted = draw_recorded(
            &fitted,
            fitted.src(),
            destination,
            &[Rectangle::new(
                expected.loc - destination.loc,
                expected.size,
            )],
        );
        assert_eq!(painted, vec![([255, 255, 255, 255], expected)]);
    }

    let source = Rectangle::new((10.0, 20.0).into(), (40.0, 20.0).into());
    let destination = phys_rect(100, 50, 80, 40);
    let solid_rect = rect(20, 25, 10, 5);
    let image = rect(40, 25, 5, 5);
    let image_color = [17, 31, 47, 255];
    let mut image_element = raster(
        Rect {
            width: 1,
            height: 1,
            ..image
        },
        1,
        image_color,
    );
    image_element.rectangle = SceneRect::from_logical(image);
    let mut art = ShellArtState::scene();
    let element =
        scene_art_element_with_rasters(&mut art, &[element(solid_rect)], &[image_element], grid);
    let painted = draw_recorded(
        &element,
        source,
        destination,
        &[Rectangle::from_size(destination.size)],
    );
    let expected_solid = phys_rect(120, 60, 20, 10);
    let expected_image = phys_rect(160, 60, 10, 10);
    let mut solid_pixels = 0;
    let mut image_pixels = 0;
    for (color, rectangle) in painted {
        let expected = if color == image_color {
            image_pixels += rectangle.size.w * rectangle.size.h;
            expected_image
        } else {
            solid_pixels += rectangle.size.w * rectangle.size.h;
            expected_solid
        };
        assert_eq!(rectangle.intersection(expected), Some(rectangle));
    }
    assert_eq!((solid_pixels, image_pixels), (200, 100));
}

#[test]
fn shell_art_box_and_raster_diffing_damages_only_changed_boxes_and_survives_front_insert() {
    use crate::desktop_protocol::{BoxCorner, BoxFill, BoxShape, SceneBox, ShapedBox};

    let grid = unscaled_grid();
    let make_box = |solid_elements_before: u32, y: i32, r: u8| SceneBox {
        solid_elements_before,
        value: ShapedBox {
            shape: BoxShape {
                rectangle: SceneRect::from_logical(rect(10, y, 20, 4)),
                corners: [BoxCorner::Radius(2 * SCENE_UNITS_PER_PIXEL as u32); 4],
            },
            fill: BoxFill::Solid {
                rgba: [r, 40, 80, 255],
            },
            border_width: 0,
            border_rgba: [0; 4],
            shadow: None,
        },
        clip: Vec::new(),
    };

    let mut art = ShellArtState::scene();
    let solids_base = vec![element(rect(0, 0, 10, 1)), element(rect(0, 70, 10, 1))];
    let boxes_base = vec![
        make_box(1, 10, 100),
        make_box(1, 30, 140),
        make_box(1, 50, 180),
    ];
    let mut rasters_base = vec![raster(rect(50, 20, 1, 1), 1, [20, 80, 160, 255])];
    rasters_base[0].rectangle = SceneRect::from_logical(rect(50, 20, 4, 4));

    art.refresh_with_optional_raster_base(
        &solids_base,
        &rasters_base,
        1,
        None,
        &boxes_base,
        &[],
        &[],
        grid,
    );

    // Mutating one box must damage only that box's bounds, not its unchanged neighbours.
    let mut boxes_one_changed = boxes_base.clone();
    boxes_one_changed[1] = make_box(1, 30, 220);
    art.refresh_with_optional_raster_base(
        &solids_base,
        &rasters_base,
        2,
        None,
        &boxes_one_changed,
        &[],
        &[],
        grid,
    );
    assert_eq!(
        damaged(&art),
        vec![(29, 6)],
        "mutating a single box must damage only that box's drawn_extent"
    );

    // Inserting a solid run in front shifts `solid_elements_before` of every trailing box and
    // raster by +1; trailing boxes and rasters remain unchanged in the suffix and must not be
    // damaged spuriously.
    let mut solids_prepended = vec![element(rect(0, 2, 10, 1))];
    solids_prepended.extend(solids_base.iter().cloned());
    let boxes_shifted: Vec<SceneBox> = boxes_one_changed
        .iter()
        .cloned()
        .map(|mut b| {
            b.solid_elements_before += 1;
            b
        })
        .collect();
    let mut rasters_shifted = rasters_base.clone();
    rasters_shifted[0].solid_elements_before += 1;

    art.refresh_with_optional_raster_base(
        &solids_prepended,
        &rasters_shifted,
        3,
        None,
        &boxes_shifted,
        &[],
        &[],
        grid,
    );
    assert_eq!(
        damaged(&art),
        vec![(2, 1)],
        "inserting a front solid must not damage trailing unchanged boxes or rasters"
    );
}
