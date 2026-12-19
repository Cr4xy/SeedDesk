//! Converts Settings' PointerSwing choices into a CursorSwing chain: the rigid pointer hangs from
//! its hotspot, with tail segments behind it from the stem end in the same fill and outline.
use super::*;
use seeddesk_core::desktop_protocol::{
    CursorSwing, CursorSwingLink, CursorSwingPhysics, MAX_CURSOR_EXTENT, MAX_CURSOR_SPANS,
    MAX_CURSOR_SWING_LENGTH_SCALE_PERMILLE, MAX_CURSOR_SWING_TIME_SCALE_PERMILLE,
    MIN_CURSOR_SWING_LENGTH_SCALE_PERMILLE, MIN_CURSOR_SWING_MASS_PERMILLE,
    MIN_CURSOR_SWING_TIME_SCALE_PERMILLE, SCENE_UNITS_PER_PIXEL,
};
use seeddesk_ui::appearance::PointerSwing;

/// The designed feel every percentage of [`PointerSwing`] is a share of.
const STIFFNESS: u32 = 250;
const DRAG_PERMILLE: u32 = 3_000;
const GRAVITY: u32 = 1_500;
const PRESS_SPIN: u32 = 12_000;
const WHEEL_SPIN: u32 = 6_000;
/// Friction in the joints at 100 %: the pieces' turning against each other
/// dies down within a few hundredths of a second, so the tail swings almost
/// as one rope with the pointer.
const JOINT_FRICTION_PERMILLE: u32 = 20_000;
/// How long one segment of the tail shows past the pointer, in cursor pixels.
const TAIL_SEGMENT: f32 = 5.0;
/// Half the thickness of the tail's fill where it leaves the pointer, and
/// the most each segment after it slims by, down to the thinnest one, in
/// cursor pixels: the tail tapers towards its tip.
const TAIL_HALF_WIDTH: f32 = 1.4;
const TAIL_TAPER: f32 = 0.1;
const TAIL_THINNEST: f32 = 0.8;
/// How finely the tail's root is searched for along the pointer, in cursor
/// pixels, and how far at most.
const TAIL_ROOT_STEP: f32 = 0.25;
const TAIL_ROOT_REACH: f32 = 64.0;

/// True only for tip-aimed cursors (arrow, hand, badged arrows); cursors whose orientation conveys
/// meaning (I-beam, resize arrows) stay still.
pub(super) fn swings(cursor: PointerCursor) -> bool {
    matches!(
        cursor,
        PointerCursor::Default
            | PointerCursor::Pointer
            | PointerCursor::ContextMenu
            | PointerCursor::Help
            | PointerCursor::Progress
            | PointerCursor::Alias
            | PointerCursor::Copy
            | PointerCursor::NoDrop
            | PointerCursor::NotAllowed
            | PointerCursor::Grab
            | PointerCursor::Grabbing
            | PointerCursor::DndAsk
            | PointerCursor::ZoomIn
            | PointerCursor::ZoomOut
    )
}

pub(super) fn swinging_cursor(
    spans: Vec<CursorSpan>,
    cursor: PointerCursor,
    scale_percent: u32,
    growth: u32,
) -> (Vec<CursorSpan>, Option<CursorSwing>) {
    let choice = seeddesk_ui::appearance::pointer_swing();
    if !choice.swings() || seeddesk_ui::appearance::reduced_motion() || !swings(cursor) {
        return (spans, None);
    }
    let key = TailKey {
        cursor,
        scale_percent,
        growth: growth.min(CURSOR_SIZE_STEPS),
        chosen: seeddesk_ui::appearance::cursor_size().percent(),
        look: PointerLook::current(),
        links: choice.links,
    };
    let Some(chain) = cached_chain(key, &spans) else {
        return (spans, None);
    };
    let (pieces, mut links, end) = chain.as_ref().clone();
    let physics = physics_of(&choice);
    for segment in links.iter_mut().skip(1) {
        segment.mass_permille = Some(tail_mass(&choice, physics.mass_permille));
        segment.stiffness = Some(share(physics.stiffness, choice.tail_stiffness));
    }
    let swing = CursorSwing {
        links,
        end,
        physics,
    };
    (pieces, Some(swing))
}

/// Everything a swinging pointer's drawn chain depends on: the pointer's own
/// art, sampled as [`cursor_art`] samples it, and how many links it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct TailKey {
    cursor: PointerCursor,
    scale_percent: u32,
    growth: u32,
    chosen: u32,
    look: PointerLook,
    links: u32,
}

/// A pointer's spans with its tail behind them, the links they swing as and
/// where the last one's weight hangs.
type Chain = (Vec<CursorSpan>, Vec<CursorSwingLink>, [i32; 2]);

thread_local! {
    /// The tail is sampled from the pointer's own ink, and a scene refresh
    /// runs on every pointer motion, so each chain is drawn once and kept, as
    /// the pointer's own art is. `None` remembers a pointer that cannot swing.
    static CHAINS: RefCell<HashMap<TailKey, Option<Rc<Chain>>>> = RefCell::new(HashMap::new());
}

fn cached_chain(key: TailKey, spans: &[CursorSpan]) -> Option<Rc<Chain>> {
    if let Some(chain) = CHAINS.with(|cache| cache.borrow().get(&key).cloned()) {
        return chain;
    }
    let sampled = cursor_sampling(key.scale_percent, key.growth);
    let chain = chain_of(spans, key.links, key.scale_percent, sampled, key.look).map(Rc::new);
    CHAINS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= MAX_CURSOR_ART {
            cache.clear();
        }
        cache.insert(key, chain.clone());
    });
    chain
}

/// Tail extends from hotspot through the ink's center of mass, rooted inside the stem end so its
/// rounded base stays tucked behind the pointer; each segment's weight sits at its midpoint.
fn chain_of(
    spans: &[CursorSpan],
    links: u32,
    scale_percent: u32,
    sampled: f32,
    look: PointerLook,
) -> Option<Chain> {
    let centre = centre_of(spans);
    let body = CursorSwingLink::new(u32::try_from(spans.len()).ok()?, [0, 0]);
    let mut pieces = spans.to_vec();
    let mut chain = vec![body];
    let mut end = centre;
    let segments = links.clamp(PointerSwing::LINKS.0, PointerSwing::LINKS.1) - 1;
    if segments > 0 {
        // Scene units per cursor pixel of the drawing.
        let unit = f64::from(SCENE_UNITS_PER_PIXEL) * f64::from(sampled) * 100.0
            / f64::from(scale_percent.max(1));
        let root = [
            (f64::from(centre[0]) / unit) as f32,
            (f64::from(centre[1]) / unit) as f32,
        ];
        let length = root[0].hypot(root[1]);
        if length <= f32::EPSILON {
            return None;
        }
        let direction = [root[0] / length, root[1] / length];
        let along = |distance: f32| {
            [
                direction[0].mul_add(distance, root[0]),
                direction[1].mul_add(distance, root[1]),
            ]
        };
        let scene = |point: [f32; 2]| {
            [
                (f64::from(point[0]) * unit).round() as i32,
                (f64::from(point[1]) * unit).round() as i32,
            ]
        };
        // Where the tail first shows past the pointer, and where it hangs
        // from: its own half thickness further in, at the stem's end.
        let hidden = (0..)
            .map(|step| step as f32 * TAIL_ROOT_STEP)
            .take_while(|distance| *distance <= TAIL_ROOT_REACH)
            .find(|distance| !inked(spans, scene(along(*distance))))
            .unwrap_or(0.0);
        chain[0].weight = Some(centre);
        let mut from = (hidden - TAIL_HALF_WIDTH).max(0.0);
        for segment in 0..segments {
            let to = hidden + TAIL_SEGMENT * (segment + 1) as f32;
            let half_width = (TAIL_HALF_WIDTH - TAIL_TAPER * segment as f32).max(TAIL_THINNEST);
            let drawn = segment_spans(
                along(from),
                along(to),
                half_width,
                scale_percent,
                sampled,
                look,
            );
            if drawn.is_empty() {
                return None;
            }
            // A pointer drawn very large, or on a dense display, has its tail
            // stop short rather than reach past the furthest a cursor may
            // reach from its hotspot or spend more spans than it may declare.
            let extent = MAX_CURSOR_EXTENT * SCENE_UNITS_PER_PIXEL;
            let reachable = |value: i32| (-extent..=extent).contains(&value);
            if pieces.len() + drawn.len() > MAX_CURSOR_SPANS
                || !scene(along(to)).into_iter().all(reachable)
                || !drawn
                    .iter()
                    .all(|span| reachable(span.dx) && reachable(span.dy))
            {
                break;
            }
            let mut link =
                CursorSwingLink::new(u32::try_from(drawn.len()).ok()?, scene(along(from)));
            link.weight = Some(scene(along((from + to) / 2.0)));
            chain.push(link);
            pieces.extend(drawn);
            from = to;
        }
        end = scene(along(from));
        if chain.len() == 1 {
            // No segment fitted: the pointer hangs by its weight alone.
            chain[0].weight = None;
            end = centre;
        }
    }
    let swing = CursorSwing {
        links: chain,
        end,
        physics: physics_of(&PointerSwing::STANDARD),
    };
    // A pointer whose weight lies on its hotspot has nothing to swing by and
    // stands still.
    swing.validate(pieces.len()).ok()?;
    Some((pieces, swing.links, swing.end))
}

fn inked(spans: &[CursorSpan], point: [i32; 2]) -> bool {
    spans.iter().any(|span| {
        span.rgba[3] >= 128
            && (span.dx..span.dx.saturating_add(span.width)).contains(&point[0])
            && (span.dy..span.dy.saturating_add(span.height)).contains(&point[1])
    })
}

/// Samples one tail segment (fill + outline, cursor px from hotspot) around its own origin and
/// shifts by whole device pixels, preserving the subpixel fraction in the drawing.
fn segment_spans(
    from: [f32; 2],
    to: [f32; 2],
    half_width: f32,
    scale_percent: u32,
    sampled: f32,
    look: PointerLook,
) -> Vec<CursorSpan> {
    let device = [from[0] * sampled, from[1] * sampled];
    let whole = [device[0].floor(), device[1].floor()];
    let start = [
        (device[0] - whole[0]) / sampled,
        (device[1] - whole[1]) / sampled,
    ];
    let finish = [start[0] + to[0] - from[0], start[1] + to[1] - from[1]];
    let ink = vec![CursorInk::stroke(
        &[(start[0], start[1]), (finish[0], finish[1])],
        half_width,
    )];
    let (shift_x, shift_y) = (whole[0] as i32, whole[1] as i32);
    let runs = ink_runs_in(ink, sampled, look)
        .into_iter()
        .map(|run| ColorRun {
            x: run.x + shift_x,
            y: run.y + shift_y,
            ..run
        })
        .collect::<Vec<_>>();
    cursor_spans_of(&runs, scale_percent)
}

pub(super) fn centre_of(spans: &[CursorSpan]) -> [i32; 2] {
    let (mut weight, mut x, mut y) = (0.0_f64, 0.0_f64, 0.0_f64);
    for span in spans {
        let mass = f64::from(span.width) * f64::from(span.height) * f64::from(span.rgba[3]);
        weight += mass;
        x += mass * (f64::from(span.dx) + f64::from(span.width) / 2.0);
        y += mass * (f64::from(span.dy) + f64::from(span.height) / 2.0);
    }
    if weight <= 0.0 {
        return [0, 0];
    }
    [(x / weight).round() as i32, (y / weight).round() as i32]
}

fn share(designed: u32, percent: u32) -> u32 {
    u32::try_from(u64::from(designed) * u64::from(percent) / 100).unwrap_or(u32::MAX)
}

fn physics_of(choice: &PointerSwing) -> CursorSwingPhysics {
    CursorSwingPhysics {
        mass_permille: share(1_000, choice.weight).max(MIN_CURSOR_SWING_MASS_PERMILLE),
        stiffness: share(STIFFNESS, choice.return_force),
        drag_permille: share(DRAG_PERMILLE, choice.air),
        gravity: share(GRAVITY, choice.gravity),
        press_spin: share(PRESS_SPIN, choice.click_nod),
        wheel_spin: share(WHEEL_SPIN, choice.scroll_spin),
        bounce: choice.edge_bounce,
        joint_friction_permille: share(JOINT_FRICTION_PERMILLE, choice.joint_friction),
        time_scale_permille: share(1_000, choice.speed).clamp(
            MIN_CURSOR_SWING_TIME_SCALE_PERMILLE,
            MAX_CURSOR_SWING_TIME_SCALE_PERMILLE,
        ),
        length_scale_permille: share(1_000, choice.size).clamp(
            MIN_CURSOR_SWING_LENGTH_SCALE_PERMILLE,
            MAX_CURSOR_SWING_LENGTH_SCALE_PERMILLE,
        ),
    }
}

fn tail_mass(choice: &PointerSwing, pointer_permille: u32) -> u32 {
    share(pointer_permille, choice.tail_weight).max(MIN_CURSOR_SWING_MASS_PERMILLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrow(scale_percent: u32) -> Vec<CursorSpan> {
        cursor_art(PointerCursor::Default, scale_percent, 0)
            .as_ref()
            .clone()
    }

    fn on(links: u32) -> PointerSwing {
        PointerSwing {
            enabled: true,
            links,
            ..PointerSwing::STANDARD
        }
    }

    fn chain(spans: &[CursorSpan], links: u32, scale_percent: u32) -> Option<Chain> {
        chain_of(
            spans,
            links,
            scale_percent,
            cursor_sampling(scale_percent, 0),
            PointerLook::current(),
        )
    }

    #[test]
    fn a_pendulum_swings_the_whole_arrow_by_its_weight() {
        let spans = arrow(100);
        let (pieces, links, end) = chain(&spans, 1, 100).expect("the arrow swings");
        assert_eq!(pieces, spans);
        assert_eq!(links.len(), 1);
        assert!(end[0] > 0 && end[1] > end[0], "{end:?}");
        assert_eq!(end, centre_of(&spans));
    }

    #[test]
    fn every_further_link_lengthens_the_tail() {
        for scale_percent in [100, 150, 200] {
            let spans = arrow(scale_percent);
            let mut reaches = Vec::new();
            for links in 1..=8 {
                let (pieces, chain_links, end) =
                    chain(&spans, links, scale_percent).expect("the arrow swings");
                assert_eq!(chain_links.len(), links as usize);
                assert_eq!(pieces[..spans.len()], spans[..], "the arrow is never cut");
                assert_eq!(chain_links[0].spans as usize, spans.len());
                let distance = |point: [i32; 2]| f64::from(point[0]).hypot(f64::from(point[1]));
                if links > 1 {
                    let centre = centre_of(&spans);
                    assert_eq!(chain_links[0].weight, Some(centre));
                    let root = chain_links[1].joint;
                    assert!(inked(&spans, root), "the root is tucked under the stem");
                    let farthest = spans
                        .iter()
                        .filter(|span| span.rgba[3] >= 128)
                        .map(|span| distance([span.dx + span.width, span.dy + span.height]))
                        .fold(0.0, f64::max);
                    assert!(
                        distance(root) > 0.85 * farthest && distance(root) > distance(centre),
                        "the tail hangs from the stem's end at {scale_percent}%: {root:?}, \
                         centre {centre:?}, farthest ink {farthest}"
                    );
                    for (index, link) in chain_links.iter().enumerate().skip(1) {
                        let [joint, weight] = CursorSwing {
                            links: chain_links.clone(),
                            end,
                            physics: physics_of(&on(links)),
                        }
                        .reach(index);
                        assert_eq!(link.weight, Some(weight));
                        assert!(distance(joint) < distance(weight), "{index}");
                    }
                }
                let points = chain_links
                    .iter()
                    .map(|link| link.joint)
                    .chain(std::iter::once(end))
                    .collect::<Vec<_>>();
                assert!(
                    points
                        .windows(2)
                        .all(|pair| distance(pair[0]) < distance(pair[1])),
                    "{points:?}"
                );
                CursorSwing {
                    links: chain_links,
                    end,
                    physics: physics_of(&on(links)),
                }
                .validate(pieces.len())
                .unwrap();
                let lowest = |spans: &[CursorSpan]| {
                    spans
                        .iter()
                        .map(|span| span.dy + span.height)
                        .max()
                        .unwrap()
                };
                reaches.push(lowest(&pieces));
            }
            assert!(
                reaches.windows(2).all(|pair| pair[0] < pair[1]),
                "each segment reaches further at {scale_percent}%: {reaches:?}"
            );
            let (pieces, links, end) = chain(&spans, PointerSwing::LINKS.1, scale_percent)
                .expect("the longest tail swings");
            assert!(links.len() > 8, "{} links", links.len());
            let extent = MAX_CURSOR_EXTENT * SCENE_UNITS_PER_PIXEL;
            assert!(end.iter().all(|value| value.abs() <= extent), "{end:?}");
            CursorSwing {
                links,
                end,
                physics: physics_of(&on(PointerSwing::LINKS.1)),
            }
            .validate(pieces.len())
            .unwrap();
        }
    }

    /// A pointer drawn as large as it can be, fully grown by a shake on a
    /// dense display, still swings: its tail stops where a cursor may reach
    /// no further rather than taking the whole swing away.
    #[test]
    fn the_largest_pointer_keeps_swinging_with_a_shorter_tail() {
        let scale_percent = 200;
        let sampled = cursor_sampling(scale_percent, CURSOR_SIZE_STEPS) * 3.0;
        let spans = arrow(scale_percent);
        let grown = spans
            .iter()
            .map(|span| CursorSpan {
                dx: span.dx * 9,
                dy: span.dy * 9,
                width: span.width * 9,
                height: span.height * 9,
                ..*span
            })
            .collect::<Vec<_>>();
        let (pieces, links, end) = chain_of(
            &grown,
            PointerSwing::LINKS.1,
            scale_percent,
            sampled,
            PointerLook::current(),
        )
        .expect("the large arrow still swings");
        assert!(
            links.len() < PointerSwing::LINKS.1 as usize,
            "{}",
            links.len()
        );
        CursorSwing {
            links,
            end,
            physics: physics_of(&on(8)),
        }
        .validate(pieces.len())
        .unwrap();
    }

    #[test]
    fn the_feel_is_a_share_of_the_designed_physics() {
        let physics = physics_of(&PointerSwing {
            weight: 200,
            return_force: 50,
            air: 0,
            gravity: 100,
            ..on(1)
        });
        assert_eq!(physics.mass_permille, 2000);
        assert_eq!(physics.stiffness, STIFFNESS / 2);
        assert_eq!(physics.drag_permille, 0);
        assert_eq!(physics.gravity, GRAVITY);
        assert_eq!(physics.joint_friction_permille, 0);
        assert_eq!(physics.time_scale_permille, 250, "a quarter of real time");
        assert_eq!(physics.length_scale_permille, 10_000, "ten times its size");
        let massive = physics_of(&PointerSwing { size: 400, ..on(1) });
        assert_eq!(massive.length_scale_permille, 4000);
        let chain_like = PointerSwing {
            speed: 50,
            joint_friction: 150,
            tail_weight: 20,
            ..on(4)
        };
        let physics = physics_of(&chain_like);
        assert_eq!(physics.time_scale_permille, 500);
        assert_eq!(
            physics.joint_friction_permille,
            JOINT_FRICTION_PERMILLE * 3 / 2
        );
        assert_eq!(tail_mass(&chain_like, physics.mass_permille), 200);
        let feather = PointerSwing {
            weight: PointerSwing::WEIGHT.0,
            tail_weight: PointerSwing::TAIL_WEIGHT.0,
            ..on(4)
        };
        assert_eq!(
            tail_mass(&feather, physics_of(&feather).mass_permille),
            seeddesk_core::desktop_protocol::MIN_CURSOR_SWING_MASS_PERMILLE
        );
        let bounded = PointerSwing {
            weight: u32::MAX,
            return_force: u32::MAX,
            ..on(1)
        }
        .bounded();
        let physics = physics_of(&bounded);
        assert_eq!(physics.mass_permille, PointerSwing::UNLIMITED * 10);
        assert_eq!(
            physics.stiffness,
            STIFFNESS * (PointerSwing::UNLIMITED / 100)
        );
        // The broker plays the most the person can ask for.
        CursorSwing {
            links: vec![CursorSwingLink::new(1, [0, 0])],
            end: [0, 10 * SCENE_UNITS_PER_PIXEL],
            physics,
        }
        .validate(1)
        .unwrap();
    }

    #[test]
    fn an_i_beam_and_a_resize_arrow_never_swing() {
        assert!(!swings(PointerCursor::Text));
        assert!(!swings(PointerCursor::EwResize));
        assert!(!swings(PointerCursor::Hidden));
        assert!(!swings(PointerCursor::ClientSurface));
        assert!(swings(PointerCursor::Default));
        assert!(swings(PointerCursor::Pointer));
    }
}
