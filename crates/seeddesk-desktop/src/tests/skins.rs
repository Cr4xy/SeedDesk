//! The skins' painter over the shell's scene: what it lays down for
//! Original, where it hands the broker shaped boxes, and that a box it draws
//! itself is the broker's own picture of that box.
use super::*;
use crate::scene_primitives::reference;
use seeddesk_core::desktop_protocol::ScenePrimitive;
use seeddesk_ui::appearance::skin::{self, Area, Corner, Corners, Fill, Painter, Shaped};
use seeddesk_ui::appearance::theme::{Color, RadiusScale, Shadow, Theme};

fn grid() -> OutputGrid {
    OutputGrid {
        output: desk_output(),
        scale_percent: 100,
    }
}

fn rounded(flat: bool) -> AppearanceGuard {
    let mut theme = Theme::original();
    theme.name = "rounded".to_owned();
    theme.label = "Rounded".to_owned();
    theme.shape.shell.radius = RadiusScale {
        small: 4,
        medium: 8,
        large: 12,
    };
    if !flat {
        let shadow = Shadow {
            offset: [0, 4],
            blur: 12,
            spread: 0,
            color: Color::rgba(0, 0, 0, 140),
        };
        theme.elevation.shell.menu = shadow;
        theme.elevation.shell.panel = shadow;
        theme.elevation.shell.popup = shadow;
    }
    AppearanceGuard::published(theme, |_| {})
}

fn composed(solids: &[SolidSceneElement], rasters: &[PendingRasterSceneElement]) -> Vec<u8> {
    let output = desk_output();
    let (width, height) = (output.width as usize, output.height as usize);
    let mut pixels = [40, 40, 40, 255].repeat(width * height);
    let mut lay = |rectangle: SceneRect, rgba: &dyn Fn(usize, usize) -> [u8; 4]| {
        let scale = grid().scale_percent;
        let left = scene_device_pixel(i64::from(rectangle.x), scale).max(0) as usize;
        let top = scene_device_pixel(i64::from(rectangle.y), scale).max(0) as usize;
        let right = (scene_device_pixel(rectangle.right(), scale) as usize).min(width);
        let bottom = (scene_device_pixel(rectangle.bottom(), scale) as usize).min(height);
        for y in top..bottom {
            for x in left..right {
                let source = rgba(x - left, y - top);
                blend_premultiplied_pixel(&mut pixels[(y * width + x) * 4..][..4], source);
            }
        }
    };
    let mut raster = rasters.iter().peekable();
    for index in 0..=solids.len() {
        while let Some(placed) = raster.next_if(|placed| placed.solids_behind == index) {
            let image = &placed.image;
            lay(placed.rectangle, &|x, y| {
                image.pixels[(y * image.width as usize + x) * 4..][..4]
                    .try_into()
                    .expect("a pixel is four bytes")
            });
        }
        if let Some(solid) = solids.get(index) {
            lay(solid.rectangle, &|_, _| solid.rgba);
        }
    }
    pixels
}

fn referenced(primitives: &[ScenePrimitive]) -> Vec<u8> {
    let output = desk_output();
    let mut pixels = [40, 40, 40, 255].repeat(output.width as usize * output.height as usize);
    let mut canvas = reference::RgbaCanvas {
        pixels: &mut pixels,
        size: [output.width as u32, output.height as u32],
        viewport: SceneRect::from_logical(output),
        scale_percent: 100,
    };
    for primitive in primitives {
        let ScenePrimitive::Box(value) = primitive else {
            panic!("the skins hand the broker no backdrop here");
        };
        reference::draw_shaped_box(&mut canvas, value).expect("the box draws on its reference");
    }
    pixels
}

#[test]
fn a_plain_box_is_laid_down_exactly_as_the_shell_always_drew_one() {
    let theme = shell_theme();
    let panel = rect(10, 20, 200, 100);
    let mut drawn = Vec::new();
    skin::menu_panel(
        &mut ScenePainter::solids(&mut drawn, grid()).claiming(Claim::Ground),
        &theme,
        area(panel),
        &menu_look(),
    );
    let mut expected = Vec::new();
    push_solid(&mut expected, panel, menu_rgba(), true);
    push_border(&mut expected, panel, menu_edge_rgba());
    assert_eq!(
        drawn, expected,
        "a panel is its plate and four bands over it"
    );

    let mut drawn = Vec::new();
    skin::dialog(
        &mut ScenePainter::solids(&mut drawn, grid())
            .claiming(Claim::Ground)
            .edge_under_face(),
        &theme,
        area(panel),
        &prompt_look(),
    );
    let border = lock_field_border();
    let mut expected = Vec::new();
    push_solid(&mut expected, panel, panel_edge_rgba(), true);
    push_solid(
        &mut expected,
        rect(
            panel.x + border,
            panel.y + border,
            panel.width - 2 * border,
            panel.height - 2 * border,
        ),
        panel_rgba(),
        true,
    );
    assert_eq!(
        drawn, expected,
        "a prompt's plate is its edge's colour with its face laid inside"
    );
    assert!(
        state_composes_no_primitive(&open_desk_menu(framed_state())),
        "Original hands the broker nothing"
    );
}

fn state_composes_no_primitive(state: &DesktopState) -> bool {
    let gpu = &state.appearance.gpu_scene;
    gpu.scene.is_empty()
        && gpu.capture.is_empty()
        && gpu.scene_boxes.is_empty()
        && gpu.capture_boxes.is_empty()
        && gpu.scene_backdrops.is_empty()
        && gpu.capture_backdrops.is_empty()
}

#[test]
fn inserted_boxes_use_only_the_anchored_composition_cut_as_their_clip_cuts_them() {
    let _theme = rounded(false);
    let panel = Area::new(100, 100, 300, 200);
    let rectangle = rect(panel.x, panel.y, panel.width, panel.height);
    let shaped = menu_look().shaped(panel, skin::State::REST).unwrap();
    let under = SolidSceneElement {
        rectangle: SceneRect::from_logical(rectangle),
        rgba: [0, 0, 200, 255],
        pointer_opaque: false,
    };
    let mut solids = vec![under.clone()];
    let primitive_sink = PrimitiveSink::open();
    let placements = PlacementSink::open(&solids);
    ScenePainter::solids(&mut solids, grid())
        .claiming(Claim::Ground)
        .shaped(&shaped);
    assert_eq!(
        solids.len(),
        2,
        "the overlap becomes a box and a pointer marker"
    );
    assert!(solids[1].pointer_opaque);
    assert_eq!(
        solids[1].rgba, POINTER_CLAIM_RGBA,
        "the broker admits the established minimum-alpha marker"
    );
    ScenePainter::solids(&mut solids, grid())
        .clipped_to(&[desk_output()])
        .shaped(&shaped);
    assert_eq!(
        solids.len(),
        3,
        "a clip containing the entire glow cuts no art"
    );
    let (mut local, mut local_rasters) = (Vec::new(), Vec::new());
    ScenePainter::layers(
        &mut SceneLayers {
            solids: &mut local,
            rasters: &mut local_rasters,
            images: true,
        },
        grid(),
    )
    .shaped(&shaped);
    assert!(
        local.len() + local_rasters.len() > 2,
        "even an empty temporary vector draws its own art"
    );
    let before = solids.len();
    {
        let _clip = ClippedSkinScope::enter();
        ScenePainter::solids(&mut solids, grid()).shaped(&shaped);
    }
    assert!(
        solids.len() > before,
        "art clipped after painting cannot escape into a GPU box"
    );
    let before = solids.len();
    ScenePainter::solids(&mut solids, grid())
        .clipped_to(&[rectangle])
        .shaped(&shaped);
    assert_eq!(
        solids.len(),
        before + 1,
        "a box its clip cuts goes to the broker behind one marker, cut there"
    );
    assert_eq!(
        solids[before].rectangle,
        SceneRect::from_logical(rectangle),
        "the marker claims only what the clip leaves"
    );
    let placed = placements.close();
    assert_eq!(placed.boxes.len(), 3);
    assert_eq!(
        placed.boxes[0].behind, 2,
        "the marker separates preceding art from the box"
    );
    assert_eq!(placed.boxes[1].behind, 3);
    assert_eq!(placed.boxes[2].behind, before + 1);
    assert!(placed.boxes[..2]
        .iter()
        .all(|placed| placed.clip.is_empty()));
    assert_eq!(
        placed.boxes[2].clip,
        vec![SceneRect::from_logical(rectangle)],
        "its shadow is cut to what the clip leaves of its reach"
    );
    assert!(placed.backdrops.is_empty());
    assert!(primitive_sink.close().is_empty());
}

#[test]
fn a_shaped_box_goes_to_the_broker_only_in_a_composition_and_over_nothing_shown() {
    let _theme = rounded(false);
    let theme = shell_theme();
    let look = menu_look();
    assert!(!look.corners.is_square() && look.glow.is_some());
    let panel = rect(100, 100, 300, 200);
    let draw = |solids: &mut Vec<SolidSceneElement>,
                rasters: &mut Vec<PendingRasterSceneElement>| {
        skin::menu_panel(
            &mut ScenePainter::layers(
                &mut SceneLayers {
                    solids,
                    rasters,
                    images: true,
                },
                grid(),
            )
            .claiming(Claim::Ground),
            &theme,
            area(panel),
            &look,
        );
    };

    let (mut solids, mut rasters) = (Vec::new(), Vec::new());
    draw(&mut solids, &mut rasters);
    assert!(
        solids.len() + rasters.len() > 1,
        "outside a composition a shaped box is drawn here"
    );

    let sink = PrimitiveSink::open();
    let (mut solids, mut rasters) = (Vec::new(), Vec::new());
    draw(&mut solids, &mut rasters);
    let primitives = sink.close();
    assert!(
        matches!(primitives.as_slice(), [ScenePrimitive::Box(_)]),
        "over nothing it is one shaped box: {primitives:?}"
    );
    assert_eq!(
        solids,
        vec![SolidSceneElement {
            rectangle: SceneRect::from_logical(panel),
            rgba: POINTER_CLAIM_RGBA,
            pointer_opaque: true,
        }],
        "and the claim its plate makes for the pointer"
    );
    assert!(rasters.is_empty());

    let sink = PrimitiveSink::open();
    let (mut solids, mut rasters) = (Vec::new(), Vec::new());
    // A label left of the panel, inside the reach of its shadow.
    push_solid(&mut solids, rect(92, 150, 6, 10), text_rgba(), false);
    draw(&mut solids, &mut rasters);
    assert!(
        sink.close().is_empty(),
        "art under the box would show through it, so it is drawn here"
    );
    assert!(solids.len() + rasters.len() > 2);
}

/// What the processor lays down for a shaped box is what the broker would
/// have drawn for it: the same reference, to within the rounding of storing
/// its colours as whole channel steps.
#[test]
fn a_box_drawn_here_is_the_broker_s_own_picture_of_it() {
    let _theme = rounded(false);
    let panel = Area::new(100, 100, 300, 200);
    // The menu's plate, a rounded face with an edge and a shadow; and a box
    // whose diagonal gradient makes every pixel of it a colour of its own,
    // which is drawn as an image where the surface may hold one.
    let plate = menu_look()
        .shaped(panel, skin::State::REST)
        .expect("a menu has a plate");
    let gradient = Shaped {
        area: Area::new(500, 100, 160, 120),
        corners: Corners::all(Corner::Cut(12.0)),
        fill: Fill::Linear {
            from: [0.0, 0.0],
            to: [1.0, 1.0],
            colors: [Color::rgb(20, 60, 200), Color::rgb(220, 40, 120)],
        },
        edge: None,
        glow: None,
    };
    for shaped in [plate, gradient] {
        let sink = PrimitiveSink::open();
        let (mut solids, mut rasters) = (Vec::new(), Vec::new());
        ScenePainter::layers(
            &mut SceneLayers {
                solids: &mut solids,
                rasters: &mut rasters,
                images: true,
            },
            grid(),
        )
        .shaped(&shaped);
        let lifted = referenced(&sink.close());
        for images in [false, true] {
            forget_processor_art();
            let (mut solids, mut rasters) = (Vec::new(), Vec::new());
            ScenePainter::layers(
                &mut SceneLayers {
                    solids: &mut solids,
                    rasters: &mut rasters,
                    images,
                },
                grid(),
            )
            .shaped(&shaped);
            assert!(
                images || rasters.is_empty(),
                "a surface that may hold no image is given none"
            );
            if images && shaped == gradient {
                assert!(
                    !rasters.is_empty(),
                    "a busy tile is an image where it may be"
                );
            }
            let drawn = composed(&solids, &rasters);
            let worst = drawn
                .iter()
                .zip(&lifted)
                .map(|(here, broker)| here.abs_diff(*broker))
                .max()
                .unwrap_or(0);
            assert!(
                worst <= 2,
                "a channel differs by {worst} from the broker's picture \
                 (images: {images}, {shaped:?})"
            );
        }
    }
}

/// Prints scene cost of a rounded shadowed menu over a window against Original for reporting;
/// asserts the menu is drawn whole and interleaved over lower shell art.
#[test]
fn a_rounded_shadowed_menu_over_a_window_keeps_its_order_and_says_what_it_costs() {
    let cost = |label: &str, state: &DesktopState| {
        let raster_bytes = state
            .scene_rasters
            .iter()
            .map(|raster| raster.image.pixels.len())
            .sum::<usize>();
        let gpu = &state.appearance.gpu_scene;
        let boxes = gpu.scene.len() + gpu.scene_boxes.len();
        eprintln!(
            "skin cost {label}: {} solids, {} rasters, {raster_bytes} raster bytes, \
             {boxes} shaped boxes",
            state.scene.len(),
            state.scene_rasters.len(),
        );
        super::style_gallery::keep_scene(state, &format!("skins-start-menu-{label}"));
        (
            state.scene.len(),
            raster_bytes,
            boxes,
            gpu.scene_boxes.clone(),
        )
    };
    let original = cost("original", &open_desk_menu(framed_state()));
    let flat = {
        let _theme = rounded(true);
        cost("rounded", &open_desk_menu(framed_state()))
    };
    let shadowed = {
        let _theme = rounded(false);
        cost("rounded-shadowed", &open_desk_menu(framed_state()))
    };
    assert_eq!(original.2, 0, "Original hands the broker nothing");
    assert_ne!(flat, original, "a rounded look changes what is composed");
    assert_ne!(shadowed, flat, "a shadow changes it again");
    assert!(
        flat.2 > 0 && shadowed.2 > 0,
        "overlapping chrome is interleaved"
    );
}
