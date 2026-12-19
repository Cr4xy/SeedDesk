//! The direct count of retained shell textures against the composition whose
//! textures it counts.
use super::*;
use crate::desktop_protocol::{
    validate_scene_backdrops, validate_scene_boxes, validate_scene_presentations, BoxCorner,
    BoxShadow, BoxShape, SceneRect, SCENE_UNITS_PER_PIXEL,
};
use crate::generation_primitives::builders;
use crate::model::Rect;
use std::collections::BTreeSet;

const UNIT: i32 = SCENE_UNITS_PER_PIXEL;

#[derive(Debug, Default)]
struct Declared {
    scene: Vec<SolidSceneElement>,
    rasters: Vec<RasterSceneElement>,
    boxes: Vec<SceneBox>,
    backdrops: Vec<SceneBackdrop>,
    presentations: Vec<ScenePresentation>,
}

impl Declared {
    fn counted(&self, grid: scene::OutputGrid) -> usize {
        kept_textures(
            &self.scene,
            &self.rasters,
            &self.boxes,
            &self.backdrops,
            &self.presentations,
            grid,
        )
    }

    fn composed(&self, grid: scene::OutputGrid) -> usize {
        fn textures(art: &ShellArtState) -> usize {
            usize::from(art.keeps_a_texture() && art.draws_anything())
                + art
                    .layers()
                    .iter()
                    .map(|layer| textures(&layer.art))
                    .sum::<usize>()
        }
        let mut art = ShellArtState::scene();
        art.refresh_with_optional_raster_base(
            &self.scene,
            &self.rasters,
            0,
            None,
            &self.boxes,
            &self.backdrops,
            &self.presentations,
            grid,
        );
        textures(&art)
    }
}

fn units(x: i32, y: i32, width: i32, height: i32) -> SceneRect {
    SceneRect {
        x,
        y,
        width,
        height,
    }
}

fn pixels(x: i32, y: i32, width: i32, height: i32) -> SceneRect {
    units(x * UNIT, y * UNIT, width * UNIT, height * UNIT)
}

fn solid(rectangle: SceneRect) -> SolidSceneElement {
    SolidSceneElement {
        rectangle,
        rgba: [255; 4],
        pointer_opaque: false,
    }
}

fn raster(before: u32, rectangle: SceneRect) -> RasterSceneElement {
    RasterSceneElement {
        solid_elements_before: before,
        rectangle,
        image: Arc::new(RasterImage {
            id: "image".to_owned(),
            width: 1,
            height: 1,
            pixels: Arc::from([255; 4].as_slice()),
        }),
        pointer_opaque: false,
    }
}

fn shaped(before: u32, rectangle: SceneRect, clip: &[SceneRect]) -> SceneBox {
    SceneBox {
        solid_elements_before: before,
        value: builders::shaped_box(rectangle, [255; 4]),
        clip: clip.to_vec(),
    }
}

fn backdrop(before: u32, rectangle: SceneRect, clip: &[SceneRect]) -> SceneBackdrop {
    SceneBackdrop {
        solid_elements_before: before,
        value: builders::backdrop_blur(
            BoxShape {
                rectangle,
                corners: [BoxCorner::Square; 4],
            },
            UNIT as u32,
            [0; 4],
        ),
        clip: clip.to_vec(),
    }
}

fn presentation(solid_elements: [u32; 2]) -> ScenePresentation {
    ScenePresentation {
        solid_elements,
        opacity: 500,
        scale: [1000; 2],
        pivot: [0; 2],
        translation: [0; 2],
        effect: None,
        track: None,
        deform: None,
    }
}

fn grid(x: i32, y: i32, device: (i32, i32), scale_percent: u32) -> scene::OutputGrid {
    let logical = |pixels: i32| (pixels * 100 + scale_percent as i32 - 1) / scale_percent as i32;
    scene::OutputGrid {
        rectangle: Rect {
            x,
            y,
            width: logical(device.0),
            height: logical(device.1),
        },
        device_width: device.0,
        device_height: device.1,
        scale_percent,
    }
}

fn grids() -> [scene::OutputGrid; 5] {
    [
        grid(0, 0, (320, 180), 100),
        grid(320, 0, (400, 225), 200),
        grid(520, 0, (350, 175), 175),
        grid(720, 0, (300, 180), 125),
        grid(-160, -90, (240, 135), 150),
    ]
}

#[test]
fn an_empty_composition_keeps_no_texture() {
    for grid in grids() {
        assert_eq!(Declared::default().counted(grid), 0);
        assert_eq!(Declared::default().composed(grid), 0);
    }
}

#[test]
fn art_counts_only_on_the_displays_it_reaches() {
    let [left, right, ..] = grids();
    let edge = left.rectangle.right() * UNIT;
    for (rectangle, expected) in [
        (units(edge - UNIT, 0, UNIT, UNIT), [1, 0]),
        (units(edge, 0, UNIT, UNIT), [0, 1]),
        // One scene unit, far thinner than a device pixel, to each side.
        (units(edge - 1, 0, 1, 1), [1, 0]),
        (units(edge, 0, 1, 1), [0, 1]),
        (units(edge - 1, 0, 2, 1), [1, 1]),
        // Nothing to draw, below every display, and further than a device
        // coordinate reaches.
        (units(0, 0, 0, UNIT), [0, 0]),
        (pixels(0, 4000, 10, 10), [0, 0]),
        (units(i32::MIN, 0, i32::MAX, UNIT), [0, 0]),
        (units(i32::MAX - 1, 0, 1, 1), [0, 0]),
    ] {
        for art in [
            Declared {
                scene: vec![solid(rectangle)],
                ..Declared::default()
            },
            Declared {
                rasters: vec![raster(0, rectangle)],
                ..Declared::default()
            },
        ] {
            assert_eq!(
                [left, right].map(|grid| art.counted(grid)),
                expected,
                "{rectangle:?}"
            );
            assert_eq!([left, right].map(|grid| art.composed(grid)), expected);
        }
    }
}

#[test]
fn each_part_between_cuts_counts_once_when_it_draws() {
    let [left, right, ..] = grids();
    let on_left = pixels(10, 10, 40, 40);
    let on_right = pixels(330, 10, 40, 40);
    let cut = Declared {
        scene: vec![solid(on_left), solid(on_left), solid(on_right)],
        backdrops: vec![backdrop(1, on_left, &[])],
        presentations: vec![presentation([1, 2])],
        ..Declared::default()
    };
    // On the left: the front, the presented run; the part between the
    // backdrop and the run holds nothing, and the rest stands elsewhere.
    assert_eq!([left, right].map(|grid| cut.counted(grid)), [2, 1]);
    assert_eq!([left, right].map(|grid| cut.composed(grid)), [2, 1]);

    // A box at a run's end stands behind it; a raster there as well.
    let behind = Declared {
        scene: vec![solid(on_left), solid(on_left)],
        rasters: vec![raster(2, on_left)],
        boxes: vec![shaped(2, on_left, &[])],
        presentations: vec![presentation([0, 2])],
        ..Declared::default()
    };
    assert_eq!(behind.counted(left), 2);
    assert_eq!(behind.composed(left), 2);

    // A whole box or backdrop must fit its display; a clipped one draws where
    // its clip meets what it reaches.
    let straddling = pixels(300, 10, 60, 40);
    for (clip, expected) in [
        (&[][..], [1, 0]),
        (&[pixels(300, 10, 20, 40)][..], [2, 0]),
        (&[pixels(320, 10, 20, 40)][..], [1, 1]),
        (&[pixels(100, 100, 20, 20)][..], [1, 0]),
        (&[pixels(315, 10, 10, 10)][..], [1, 0]),
    ] {
        let art = Declared {
            scene: vec![solid(on_left)],
            boxes: vec![shaped(1, straddling, clip)],
            backdrops: vec![backdrop(1, on_left, &[])],
            ..Declared::default()
        };
        assert_eq!(
            [left, right].map(|grid| art.counted(grid)),
            expected,
            "{clip:?}"
        );
        assert_eq!([left, right].map(|grid| art.composed(grid)), expected);
    }
}

struct Numbers(u64);

impl Numbers {
    fn below(&mut self, bound: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 32) as u32) % bound
    }

    fn rectangle(&mut self) -> SceneRect {
        let xs = [-160, 0, 320, 520, 720, 960].map(|x| x * UNIT);
        let ys = [-90, 0, 90, 100, 180].map(|y| y * UNIT);
        let nudge = |numbers: &mut Self| [-1, 0, 1, -UNIT, UNIT / 3][numbers.below(5) as usize];
        let x = xs[self.below(6) as usize] + nudge(self);
        let y = ys[self.below(5) as usize] + nudge(self);
        let lengths = [1, UNIT / 2, UNIT, 20 * UNIT, 100 * UNIT, 320 * UNIT];
        let width = lengths[self.below(6) as usize];
        let height = lengths[self.below(6) as usize];
        if self.below(2) == 0 {
            units(x, y, width, height)
        } else {
            units(x - width, y - height, width, height)
        }
    }

    fn clip(&mut self) -> Vec<SceneRect> {
        (0..self.below(3)).map(|_| self.rectangle()).collect()
    }

    fn insertions(&mut self, most: u32, solids: u32) -> Vec<u32> {
        let mut at = (0..self.below(most + 1))
            .map(|_| self.below(solids + 1))
            .collect::<Vec<_>>();
        at.sort_unstable();
        at
    }

    fn declared(&mut self) -> Declared {
        let solids = self.below(7);
        let scene = (0..solids).map(|_| solid(self.rectangle())).collect();
        let rasters = self.insertions(4, solids);
        let rasters = rasters
            .into_iter()
            .map(|at| raster(at, self.rectangle()))
            .collect();
        let boxes = self.insertions(4, solids);
        let boxes = boxes
            .into_iter()
            .map(|at| {
                let mut placed = shaped(at, self.rectangle(), &self.clip());
                if self.below(3) == 0 {
                    placed.value.shadow = Some(BoxShadow {
                        rgba: [0, 0, 0, 200],
                        blur_radius: 4 * UNIT as u32,
                        offset: [UNIT, 2 * UNIT],
                    });
                }
                placed
            })
            .collect();
        let backdrops = self.insertions(2, solids);
        let backdrops = backdrops
            .into_iter()
            .map(|at| backdrop(at, self.rectangle(), &self.clip()))
            .collect();
        let mut presentations = Vec::new();
        let mut start = 0;
        while start < solids && presentations.len() < 3 {
            start += self.below(3);
            let end = start + 1 + self.below(3);
            if end > solids {
                break;
            }
            presentations.push(presentation([start, end]));
            start = end;
        }
        Declared {
            scene,
            rasters,
            boxes,
            backdrops,
            presentations,
        }
    }
}

#[test]
fn the_direct_count_is_the_composed_count_on_displays_of_every_scale() {
    let mut numbers = Numbers(0x5eed_de5c_0000_0001);
    let mut seen = BTreeSet::new();
    let mut compared = 0;
    while compared < 4000 {
        let art = numbers.declared();
        let solids = art.scene.len();
        if validate_scene_boxes(&art.boxes, solids).is_err()
            || validate_scene_backdrops(&art.backdrops, solids).is_err()
            || validate_scene_presentations(&art.presentations, &art.backdrops, solids).is_err()
        {
            continue;
        }
        compared += 1;
        for grid in grids() {
            let counted = art.counted(grid);
            assert_eq!(counted, art.composed(grid), "{grid:?} {art:#?}");
            seen.insert(counted);
        }
    }
    assert!(
        (0..=4).all(|count| seen.contains(&count)),
        "the compositions reached too few counts: {seen:?}"
    );
}
