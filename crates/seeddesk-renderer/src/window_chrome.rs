//! Drawing a window's title bar, frame and focus ring where the window is.
//!
//! The desktop composes the chrome of every window into the retained scene,
//! where the window stands when nothing moves it, and gathers each window's
//! under groups named after it (`window_chrome_group`). It is drawn there, over
//! all windows, for as long as every window of the frame stands still.
//!
//! Once one of them is moved, faded or bent
//! (`CompositedSurfacePlacement::chrome`), [`WindowChromePictures::carry`]
//! takes each window's chrome out of that layer and draws it right above the
//! window instead, so that nothing of a window lies over one in front of it. A
//! window's chrome takes the transform and the opacity its surface has. That of
//! a bent window is painted into pictures first, and those are bent through the
//! very lattice the surface is bent through: one sheet, which cannot tear.
//!
//! A window whose chrome cannot be pictured is not bent at all
//! ([`WindowChromePictures::prepare`] says so beforehand).
//!
//! A window effect measured over the whole window (`SurfaceWindowEffect::frame`) takes the chrome
//! into the effect: the surface and the pictures of its chrome are drawn together into one
//! picture of the whole window ([`WindowChromePictures::window_image`]), which the effect reads
//! as its window, and [`WindowChromePictures::carry`] draws that chrome nowhere else.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use seeddesk_core::renderer_protocol::{
    window_chrome_group, CompositedSurfaceLayer, CompositedSurfacePlacement, SurfaceDeform,
    SurfaceDeformLattice, SurfaceWindowChrome, WindowChromePart, DESKTOP_DECORATION_TAG,
};
use seeddesk_render::effects::deform::{ControlLattice, GenericDeformLattice};
use seeddesk_render::{
    ColorSpaceMode, RenderTier, SceneRenderer, SceneRendererConfig, SurfaceAlpha,
};
use seeddesk_scene::{
    BoxFill, ClipShape, ColorRgba, FrameEvalContext, NodeId, NodeKind, RectF, ResourceId,
    SceneError, SceneId, SceneNode, SceneTree, SurfaceId, TileCacheHint, Transform3D,
};

/// The surfaces chrome pictures are registered under, apart from every
/// client's, whose numbers the broker counts up from one.
const PICTURE_SURFACE_BASE: u64 = 0xFFFF_FC00_0000_0000;

/// The surfaces a whole window's picture is registered under, one for each window number below
/// [`MOST_IMAGED_WINDOW`], apart from every client's and every chrome picture's.
const WINDOW_IMAGE_SURFACE_BASE: u64 = 0xFFFF_FA00_0000_0000;
const MOST_IMAGED_WINDOW: u64 = 1 << 40;

/// Placement `i` reserves [`NODE_STRIDE`] node ids from here on for its chrome:
/// a group for all of it, then one mesh for each picture.
pub(crate) const NODE_BASE: u64 = 0xFFFF_FB00_0000_0000;
pub(crate) const NODE_STRIDE: u64 = 1 + MOST_STRIPS as u64;

/// The layers of the desktop's scene chrome is composed into, and the root they
/// hang from.
const DESKTOP_ROOT: NodeId = NodeId(1);
const CHROME_LAYER: NodeId = NodeId(5);
const VEIL_LAYER: NodeId = NodeId(6);
/// Glints that run along title bars where those were composed.
const LIVE_TITLE_LAYER: NodeId = NodeId(10);

const MOST_STRIPS: usize = 8;

/// How far inside a window's content its chrome is looked for at the least,
/// before the rest of the content is known to be free of it, in logical pixels.
const INNER_REACH: f32 = 32.0;

/// The most device pixels one window's pictures may hold together: a window
/// filling a display of 8K whose chrome covers all of it.
const MOST_PICTURE_PIXELS: f32 = 7680.0 * 4320.0;

/// How many threads paint one window's pictures: a frame waits for them, and a
/// wide soft shadow round a large window is most of a refresh on one alone.
const MOST_PAINTERS: usize = 8;

/// Pixels a painter takes on at once. A soft shadow costs many times what
/// empty space does, so the painters share the pictures out as they go.
const BAND_PIXELS: u32 = 1 << 15;

/// One piece of a window's chrome as a picture.
struct Picture {
    /// What it shows, relative to the window's frame.
    rect: RectF,
    surface: SurfaceId,
}

/// One window's chrome in pictures, at one scale.
struct Pictured {
    window: u64,
    scale: f32,
    /// What was painted, relative to the window's frame: the same art at
    /// another place is the same picture.
    art: Art,
    content: RectF,
    /// All that the pictures show, relative to the window's frame: the soft
    /// shadow and the focus ring stand outside of that.
    covers: RectF,
    pictures: Vec<Picture>,
    /// The outputs whose last frame drew it.
    shown_on: BTreeSet<u32>,
}

#[derive(Default)]
pub(crate) struct WindowChromePictures {
    pictured: Vec<Pictured>,
    next_surface: u64,
    /// Pictures of whole windows, surface and chrome together, that window effects read.
    imaged: Vec<Imaged>,
}

/// What a picture of a whole window was drawn from: equal ones draw the same picture.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowImageKey {
    buffer_id: u64,
    source_rect: [f32; 4],
    color_description_id: Option<u64>,
    content: RectF,
    region: RectF,
    size: [u32; 2],
    pictures: Vec<(SurfaceId, RectF)>,
}

/// A whole window laid out to be drawn into its picture.
pub(crate) struct WindowImageScene {
    /// The surface the picture is registered under.
    pub(crate) surface: SurfaceId,
    /// The surface and its chrome's pictures, scaled so that the window fills `size` pixels.
    pub(crate) tree: SceneTree,
    pub(crate) size: [u32; 2],
    pub(crate) key: WindowImageKey,
}

/// A picture of a whole window the renderer holds.
struct Imaged {
    surface: SurfaceId,
    window: u64,
    key: WindowImageKey,
    /// The outputs whose last frame drew it.
    shown_on: BTreeSet<u32>,
}

/// The surface `placement`'s whole window is pictured under while a window effect is measured
/// over it (`SurfaceWindowEffect::frame`) and its chrome is carried along. `None` while the
/// effect is measured over the surface alone, and for a placement protected from theme effects.
pub(crate) fn window_image_surface(placement: &CompositedSurfacePlacement) -> Option<SurfaceId> {
    let chrome = placement.chrome.as_ref()?;
    placement.effect.as_ref()?.frame?;
    (!placement.shows_host_card && chrome.window < MOST_IMAGED_WINDOW)
        .then(|| SurfaceId(WINDOW_IMAGE_SURFACE_BASE + chrome.window))
}

/// A window's chrome, copied out of the scene.
#[derive(Default, PartialEq)]
struct Art {
    /// Children before the groups that hold them.
    nodes: Vec<SceneNode>,
    top: Vec<NodeId>,
}

/// Where some of the art lies, and whether what lies inside its edges is
/// see-through.
struct Covered {
    rect: RectF,
    hollow: bool,
}

/// What of a window's chrome is in `tree`, in the order it is painted.
fn chrome_groups(tree: &SceneTree, window: u64) -> impl Iterator<Item = NodeId> + '_ {
    WindowChromePart::PAINTED
        .into_iter()
        .filter_map(move |part| window_chrome_group(window, part).map(NodeId))
        .filter(|id| tree.node(*id).is_some())
}

/// `rect` where `chrome`'s window stands before it is moved.
fn unmoved(chrome: &SurfaceWindowChrome, rect: [f32; 4]) -> RectF {
    let at = |axis: usize| {
        chrome.pivot[axis]
            + (rect[axis] - chrome.pivot[axis] - chrome.translation[axis]) / chrome.scale[axis]
    };
    RectF::new(
        at(0),
        at(1),
        rect[2] / chrome.scale[0],
        rect[3] / chrome.scale[1],
    )
}

fn rect_of([x, y, width, height]: [f32; 4]) -> RectF {
    RectF::new(x, y, width, height)
}

/// Where `frame`, a rectangle shown as `chrome`'s window is shown, stands before that window is
/// moved.
pub(crate) fn resting_frame(chrome: &SurfaceWindowChrome, frame: [f32; 4]) -> RectF {
    unmoved(chrome, frame)
}

/// Where `placement`'s surface stands before its window is moved.
pub(crate) fn resting_content(
    placement: &CompositedSurfacePlacement,
    chrome: &SurfaceWindowChrome,
) -> RectF {
    unmoved(chrome, placement.bounds)
}

/// All of the window `placement` is the content of, before it is moved: its
/// title bar and its surface, with any shadow its program draws round itself.
pub(crate) fn resting_window(
    placement: &CompositedSurfacePlacement,
    chrome: &SurfaceWindowChrome,
) -> RectF {
    rect_of(chrome.frame).union(resting_content(placement, chrome))
}

/// Whether `placement`'s window is shown other than its chrome was composed.
fn is_carried(placement: &CompositedSurfacePlacement) -> bool {
    window_image_surface(placement).is_some()
        || placement.chrome.is_some_and(|chrome| {
            !chrome.stands()
                || placement.opacity < 1.0
                || chrome.clip.is_some()
                || chrome.opacity.is_some()
        })
        || (placement.chrome.is_some() && placement.deform.is_some())
}

/// Lengths of the art are kept to the scene's own grid, so that the same art at
/// another place compares equal.
fn grid(length: f32) -> f32 {
    (length * 1024.0).round() / 1024.0
}

impl Art {
    /// Copies the group `id` and all below it out of `tree`, measured from
    /// `origin`. `false` when something in it cannot be pictured.
    fn take(
        &mut self,
        tree: &SceneTree,
        id: NodeId,
        origin: [f32; 2],
        plain: bool,
        covered: &mut Vec<Covered>,
    ) -> bool {
        let before = covered.len();
        let Some(taken) = self.copy(tree, id, origin, plain, None, covered) else {
            covered.truncate(before);
            return false;
        };
        self.top.extend(taken);
        true
    }

    /// The copy of node `id`, `Some(None)` for one that draws nothing.
    fn copy(
        &mut self,
        tree: &SceneTree,
        id: NodeId,
        origin: [f32; 2],
        plain: bool,
        clip: Option<RectF>,
        covered: &mut Vec<Covered>,
    ) -> Option<Option<NodeId>> {
        if plain && id.0 >> 56 == u64::from(DESKTOP_DECORATION_TAG) {
            return Some(None);
        }
        let node = tree.node(id)?;
        if !node.animations.is_empty() || node.surface_effect.is_some() {
            return None;
        }
        let shift = |rect: RectF| {
            RectF::new(
                grid(rect.x - origin[0]),
                grid(rect.y - origin[1]),
                grid(rect.width),
                grid(rect.height),
            )
        };
        let mut cover = |rect: RectF, hollow: bool| {
            let shown = clip.map_or(Some(rect), |clip| rect.intersect(clip));
            if let Some(rect) = shown.filter(|rect| !rect.is_empty()) {
                covered.push(Covered { rect, hollow });
            }
        };
        let kind = match &node.kind {
            NodeKind::Group {
                transform,
                clip: cut,
                opacity,
                children,
                ..
            } => {
                if *transform != Transform3D::IDENTITY {
                    return None;
                }
                let cut = match cut {
                    None => None,
                    Some(ClipShape::Rect(rect)) => Some(ClipShape::Rect(shift(*rect))),
                    Some(ClipShape::RoundedRect { rect, corners }) => {
                        Some(ClipShape::RoundedRect {
                            rect: shift(*rect),
                            corners: *corners,
                        })
                    }
                };
                let inner = match &cut {
                    None => clip,
                    Some(ClipShape::Rect(rect) | ClipShape::RoundedRect { rect, .. }) => {
                        match clip.map_or(Some(*rect), |clip| rect.intersect(clip)) {
                            Some(inner) => Some(inner),
                            None => return Some(None),
                        }
                    }
                };
                let mut held = Vec::with_capacity(children.len());
                for &child in children {
                    held.extend(self.copy(tree, child, origin, plain, inner, covered)?);
                }
                NodeKind::Group {
                    transform: Transform3D::IDENTITY,
                    clip: cut,
                    opacity: *opacity,
                    tile_cache: TileCacheHint::Dynamic,
                    children: held,
                }
            }
            NodeKind::SolidRuns { bounds, runs } => {
                let mut runs = runs.clone();
                for run in &mut runs {
                    run.rect = shift(run.rect);
                    cover(run.rect, false);
                }
                NodeKind::SolidRuns {
                    bounds: shift(*bounds),
                    runs,
                }
            }
            NodeKind::SdfBox {
                bounds,
                corners,
                fill,
                border_width,
                border_color,
                shadow,
            } => {
                let bounds = shift(*bounds);
                let clear = matches!(fill, BoxFill::Solid(color) if color.0[3] <= 0.0);
                match shadow.as_ref().filter(|shadow| shadow.color.0[3] > 0.0) {
                    Some(shadow) => {
                        let pad = shadow.spread.max(0.0) + (shadow.blur_radius * 1.5).ceil() + 1.0;
                        let cast = bounds
                            .translate(shadow.offset[0], shadow.offset[1])
                            .expand(pad);
                        cover(bounds.expand(1.0).union(cast), false);
                    }
                    None => cover(
                        bounds.expand(1.0),
                        clear && *border_width < INNER_REACH / 2.0,
                    ),
                }
                NodeKind::SdfBox {
                    bounds,
                    corners: *corners,
                    fill: *fill,
                    border_width: *border_width,
                    border_color: *border_color,
                    shadow: *shadow,
                }
            }
            NodeKind::Image {
                bounds,
                source_rect,
                resource_id,
                tint,
                sampling,
            } => {
                let bounds = shift(*bounds);
                cover(bounds, false);
                NodeKind::Image {
                    bounds,
                    source_rect: *source_rect,
                    resource_id: *resource_id,
                    tint: *tint,
                    sampling: *sampling,
                }
            }
            // Behind a bent window stands something else at every point of
            // it: the veil keeps its tint alone, as one that flies does.
            NodeKind::BackdropBlur {
                bounds,
                corners,
                tint,
                ..
            } => {
                let bounds = shift(*bounds);
                cover(bounds, false);
                NodeKind::SdfBox {
                    bounds,
                    corners: *corners,
                    fill: BoxFill::Solid(*tint),
                    border_width: 0.0,
                    border_color: ColorRgba::TRANSPARENT,
                    shadow: None,
                }
            }
            NodeKind::ControlAnchorNode { .. } => return Some(None),
            _ => return None,
        };
        // Numbered in the order they come, so equal art has equal nodes.
        let copied = NodeId(self.nodes.len() as u64 + 2);
        self.nodes.push(SceneNode::new(copied, kind));
        Some(Some(copied))
    }
}

/// The rectangles that together hold all of `covered`, cut along the edges of
/// `content`: a picture ending there keeps its colour up to the very edge, so
/// nothing behind the window shines through where the two meet.
fn strips(covered: &[Covered], content: RectF) -> Vec<RectF> {
    let Some(all) = covered
        .iter()
        .map(|covered| covered.rect)
        .reduce(|all, rect| all.union(rect))
    else {
        return Vec::new();
    };
    let between = |left: f32, top: f32, right: f32, bottom: f32| {
        RectF::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
    };
    let (left, right) = (all.x.min(content.x), all.right().max(content.right()));
    let hollow = untouched(covered, content);
    let mut strips = vec![
        between(left, all.y.min(content.y), right, content.y),
        between(left, content.bottom(), right, all.bottom()),
        between(left, content.y, content.x, content.bottom()),
        between(content.right(), content.y, right, content.bottom()),
    ];
    if let Some(hollow) = hollow {
        strips.extend([
            between(content.x, content.y, hollow.x, content.bottom()),
            between(hollow.right(), content.y, content.right(), content.bottom()),
            between(hollow.x, content.y, hollow.right(), hollow.y),
            between(hollow.x, hollow.bottom(), hollow.right(), content.bottom()),
        ]);
    } else {
        strips.push(content);
    }
    strips.retain(|strip| {
        !strip.is_empty()
            && covered.iter().any(|covered| {
                covered.rect.intersect(*strip).is_some_and(|shared| {
                    // A hollow box touches only where its edge may run.
                    !shared.is_empty()
                        && !(covered.hollow
                            && inside(*strip, covered.rect.expand(-INNER_REACH / 2.0)))
                })
            })
    });
    debug_assert!(strips.len() <= MOST_STRIPS);
    strips
}

/// The middle of `content` no art but hollow boxes reaches: [`INNER_REACH`] in
/// from every edge, and past what reaches further, such as the soft shadow a
/// title bar casts down. `None` where that leaves nothing.
fn untouched(covered: &[Covered], content: RectF) -> Option<RectF> {
    let mut middle = content.expand(-INNER_REACH);
    for covered in covered.iter().filter(|covered| !covered.hollow) {
        if middle.is_empty() {
            return None;
        }
        let rect = covered.rect;
        if rect
            .intersect(middle)
            .is_none_or(|shared| shared.is_empty())
        {
            continue;
        }
        // Whole logical pixels, which every picture is cut along.
        let left = (rect.right() - content.x).ceil() + content.x;
        let top = (rect.bottom() - content.y).ceil() + content.y;
        let right = (rect.x - content.x).floor() + content.x;
        let bottom = (rect.y - content.y).floor() + content.y;
        let kept = |left: f32, top: f32, right: f32, bottom: f32| {
            RectF::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        };
        middle = [
            kept(left, middle.y, middle.right(), middle.bottom()),
            kept(middle.x, top, middle.right(), middle.bottom()),
            kept(middle.x, middle.y, right, middle.bottom()),
            kept(middle.x, middle.y, middle.right(), bottom),
        ]
        .into_iter()
        .max_by(|one, other| (one.width * one.height).total_cmp(&(other.width * other.height)))?;
    }
    (!middle.is_empty()).then_some(middle)
}

fn inside(inner: RectF, outer: RectF) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

/// Some whole rows of one strip's picture.
#[derive(Clone, Copy)]
struct Band {
    strip: usize,
    first_row: u32,
    rows: u32,
}

/// Pictures of `sizes` cut into bands of about [`BAND_PIXELS`]. Every pixel is
/// painted by itself, so a picture put together from bands is the picture
/// painted whole.
fn bands(sizes: &[[u32; 2]]) -> Vec<Band> {
    let mut bands = Vec::new();
    for (strip, &[width, height]) in sizes.iter().enumerate() {
        let rows = BAND_PIXELS.div_ceil(width).min(height);
        bands.extend((0..height).step_by(rows as usize).map(|first_row| Band {
            strip,
            first_row,
            rows: rows.min(height - first_row),
        }));
    }
    bands
}

/// A picture `renderer` holds that `art` shows.
struct LentImage<'a> {
    id: ResourceId,
    pixels: &'a [u8],
    size: [u32; 2],
    premultiplied: bool,
}

fn lent_images<'a>(art: &Art, renderer: &'a SceneRenderer) -> Vec<LentImage<'a>> {
    let atlas = renderer.atlas();
    let mut images: Vec<LentImage<'a>> = Vec::new();
    for node in &art.nodes {
        let NodeKind::Image { resource_id, .. } = &node.kind else {
            continue;
        };
        if images.iter().any(|image| image.id == *resource_id) {
            continue;
        }
        images.extend(atlas.peek_image(*resource_id).and_then(|region| {
            let (pixels, width, height) = atlas.page_pixels(region.page)?;
            // Every picture of the shell's has a page of its own.
            ((region.x, region.y) == (0, 0) && (region.width, region.height) == (width, height))
                .then(|| LentImage {
                    id: *resource_id,
                    pixels,
                    size: [width, height],
                    premultiplied: atlas.image_is_premultiplied(*resource_id),
                })
        }));
    }
    images
}

/// A window's art laid out before a painter of its own on the CPU, apart from
/// the renderer of the frame, whose targets and damage it so leaves alone.
struct Canvas<'a> {
    painter: SceneRenderer,
    art: &'a Art,
    tree: SceneTree,
}

impl<'a> Canvas<'a> {
    fn new(art: &'a Art, images: &[LentImage<'_>]) -> anyhow::Result<Self> {
        let config = SceneRendererConfig {
            color_mode: ColorSpaceMode::EncodedSrgb,
            background: ColorRgba::TRANSPARENT,
            ..SceneRendererConfig::default()
        };
        let mut canvas = Self {
            painter: SceneRenderer::with_tier(RenderTier::Cpu, config)?,
            art,
            tree: SceneTree::new(SceneId(1)),
        };
        for image in images {
            canvas.painter.register_raster_image(
                image.id,
                image.size[0],
                image.size[1],
                image.pixels,
                image.premultiplied,
            )?;
        }
        for node in &art.nodes {
            canvas.tree.upsert_node(node.clone())?;
        }
        Ok(canvas)
    }

    /// `band` of what `rect` holds of the art, `size` pixels in all.
    fn paint(&mut self, rect: RectF, size: [u32; 2], band: &Band) -> anyhow::Result<Arc<Vec<u8>>> {
        let root = NodeId(1);
        let [across, down] = size.map(|side| side as f32);
        self.tree.upsert_node(SceneNode::new(
            root,
            NodeKind::Group {
                transform: Transform3D::translation(0.0, -(band.first_row as f32), 0.0)
                    .then(Transform3D::scale(
                        across / rect.width,
                        down / rect.height,
                        1.0,
                    ))
                    .then(Transform3D::translation(-rect.x, -rect.y, 0.0)),
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: self.art.top.clone(),
            },
        ))?;
        self.tree.set_root(Some(root))?;
        self.painter.invalidate_frame();
        let painted = self.painter.render_scene_shared(
            &self.tree,
            &FrameEvalContext::default(),
            [size[0], band.rows],
        )?;
        Ok(painted.pixels)
    }
}

impl WindowChromePictures {
    /// Has the chrome of the window `placement` is the content of ready to be
    /// bent with it, `scale` device pixels to a logical one. `plain` leaves the
    /// theme's decorations out of it.
    ///
    /// `false` where the window must stay flat: its title bar is not in
    /// `tree`, or holds something that cannot be pictured.
    pub(crate) fn prepare(
        &mut self,
        tree: &SceneTree,
        placement: &CompositedSurfacePlacement,
        output_id: u32,
        scale: f32,
        plain: bool,
        renderer: &mut SceneRenderer,
    ) -> bool {
        let Some(chrome) = &placement.chrome else {
            return true;
        };
        let origin = [chrome.frame[0], chrome.frame[1]];
        let content = resting_content(placement, chrome).translate(-origin[0], -origin[1]);
        let content = RectF::new(
            grid(content.x),
            grid(content.y),
            grid(content.width),
            grid(content.height),
        );
        let bar = window_chrome_group(chrome.window, WindowChromePart::Bar).map(NodeId);
        let frame = RectF::new(0.0, 0.0, chrome.frame[2], chrome.frame[3]);
        // Half a pixel off is a surface that has yet to follow its frame.
        let framed = !inside(frame, content.expand(0.5));
        if framed && !bar.is_some_and(|bar| tree.node(bar).is_some()) {
            return false;
        }
        let mut art = Art::default();
        let mut covered = Vec::new();
        for group in chrome_groups(tree, chrome.window) {
            if !art.take(tree, group, origin, plain, &mut covered) {
                return false;
            }
        }
        let same =
            |kept: &Pictured| kept.scale == scale && kept.content == content && kept.art == art;
        // This output draws one picture of a window, never an older one too.
        self.forget(output_id, renderer, |kept| {
            kept.window == chrome.window && !same(kept)
        });
        if let Some(kept) = self
            .pictured
            .iter_mut()
            .find(|kept| kept.window == chrome.window && same(kept))
        {
            kept.shown_on.insert(output_id);
            return true;
        }
        let strips = strips(&covered, content);
        let pixels: f32 = strips
            .iter()
            .map(|strip| strip.width * scale * strip.height * scale)
            .sum();
        if pixels > MOST_PICTURE_PIXELS {
            return false;
        }
        let pictures = match self.paint(&art, &strips, scale, renderer) {
            Ok(pictures) => pictures,
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    "a window stays flat because its title bar could not be pictured"
                );
                return false;
            }
        };
        let covers = covered
            .iter()
            .map(|covered| covered.rect)
            .fold(frame, |all, rect| all.union(rect));
        self.pictured.push(Pictured {
            window: chrome.window,
            scale,
            art,
            content,
            covers,
            pictures,
            shown_on: BTreeSet::from([output_id]),
        });
        true
    }

    /// Paints what each of `strips` holds of `art` and hands it to `renderer`.
    fn paint(
        &mut self,
        art: &Art,
        strips: &[RectF],
        scale: f32,
        renderer: &mut SceneRenderer,
    ) -> anyhow::Result<Vec<Picture>> {
        let sizes: Vec<[u32; 2]> = strips
            .iter()
            .map(|strip| {
                [strip.width, strip.height].map(|side| (side * scale).ceil().max(1.0) as u32)
            })
            .collect();
        let bands = bands(&sizes);
        let most = std::thread::available_parallelism().map_or(1, |most| most.get() / 2);
        let threads = bands.len().min(MOST_PAINTERS).min(most).max(1);
        let images = lent_images(art, renderer);
        let next = AtomicUsize::new(0);
        let work = || {
            let mut painted = Vec::new();
            let mut canvas = Canvas::new(art, &images)?;
            while let Some(band) = bands.get(next.fetch_add(1, Ordering::Relaxed)) {
                let pixels = canvas.paint(strips[band.strip], sizes[band.strip], band)?;
                painted.push((*band, pixels));
            }
            anyhow::Ok(painted)
        };
        let mut painted = std::thread::scope(|scope| {
            let others: Vec<_> = (1..threads).map(|_| scope.spawn(work)).collect();
            let mut painted = work()?;
            for other in others {
                painted.extend(
                    other
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?,
                );
            }
            anyhow::Ok(painted)
        })?;
        painted.sort_unstable_by_key(|(band, _)| (band.strip, band.first_row));

        let mut whole = vec![Vec::new(); strips.len()];
        for (band, pixels) in painted {
            if whole[band.strip].is_empty() {
                whole[band.strip] = Arc::unwrap_or_clone(pixels);
            } else {
                whole[band.strip].extend_from_slice(&pixels);
            }
        }
        let mut pictures = Vec::with_capacity(strips.len());
        for ((rect, [width, height]), pixels) in strips.iter().zip(&sizes).zip(whole) {
            let surface = SurfaceId(PICTURE_SURFACE_BASE + self.next_surface);
            self.next_surface += 1;
            if let Err(error) = renderer.register_external_surface_shared(
                surface,
                *width,
                *height,
                Arc::new(pixels),
                SurfaceAlpha::Straight,
            ) {
                for Picture { surface, .. } in pictures {
                    renderer.unregister_external_surface(surface);
                }
                return Err(error);
            }
            pictures.push(Picture {
                rect: *rect,
                surface,
            });
        }
        Ok(pictures)
    }

    /// `output_id` draws none of the pictures that `goes` any more. Those no
    /// output draws are let go of.
    fn forget(
        &mut self,
        output_id: u32,
        renderer: &mut SceneRenderer,
        goes: impl Fn(&Pictured) -> bool,
    ) {
        self.pictured.retain_mut(|kept| {
            if goes(kept) {
                kept.shown_on.remove(&output_id);
            }
            let kept_on = !kept.shown_on.is_empty();
            if !kept_on {
                for picture in &kept.pictures {
                    renderer.unregister_external_surface(picture.surface);
                }
            }
            kept_on
        });
    }

    /// `output_id` bends or pictures the title bars of `windows` and of no others any more, and
    /// pictures the whole of no other window.
    pub(crate) fn keep_only(
        &mut self,
        output_id: u32,
        windows: &BTreeSet<u64>,
        renderer: &mut SceneRenderer,
    ) {
        self.forget(output_id, renderer, |kept| !windows.contains(&kept.window));
        self.keep_window_images_only(output_id, windows, renderer);
    }

    /// `output_id` pictures the whole of `windows` and of no others any more. Pictures no output
    /// draws are let go of.
    pub(crate) fn keep_window_images_only(
        &mut self,
        output_id: u32,
        windows: &BTreeSet<u64>,
        renderer: &mut SceneRenderer,
    ) {
        self.imaged.retain_mut(|kept| {
            if !windows.contains(&kept.window) {
                kept.shown_on.remove(&output_id);
            }
            let kept_on = !kept.shown_on.is_empty();
            if !kept_on {
                renderer.unregister_external_surface(kept.surface);
            }
            kept_on
        });
    }

    /// Lets go of every picture: another theme draws other title bars.
    pub(crate) fn clear(&mut self, renderer: &mut SceneRenderer) {
        for picture in self.pictured.drain(..).flat_map(|kept| kept.pictures) {
            renderer.unregister_external_surface(picture.surface);
        }
        for kept in self.imaged.drain(..) {
            renderer.unregister_external_surface(kept.surface);
        }
    }

    /// Lays out the whole window `placement` is the content of, as its window effect is measured
    /// over it (`SurfaceWindowEffect::frame`), to be pictured for `output_id` at `scale` device
    /// pixels to a logical one: its surface, and over it the pictures of its chrome
    /// [`Self::prepare`] made for that output. `None` where it cannot be pictured.
    pub(crate) fn window_image(
        &self,
        placement: &CompositedSurfacePlacement,
        output_id: u32,
        scale: f32,
    ) -> Option<WindowImageScene> {
        let surface = window_image_surface(placement)?;
        let chrome = placement.chrome.as_ref()?;
        let frame = placement.effect.as_ref()?.frame?;
        let kept = self.shown_on(chrome.window, output_id)?;
        // Where the whole window rests, as its chrome was composed.
        let region = resting_frame(chrome, frame);
        if !(region.width.is_finite()
            && region.height.is_finite()
            && region.width > 0.0
            && region.height > 0.0
            && scale.is_finite()
            && scale > 0.0)
        {
            return None;
        }
        let size = [region.width, region.height].map(|side| (side * scale).ceil().max(1.0));
        if size[0] * size[1] > MOST_PICTURE_PIXELS {
            return None;
        }
        let size = size.map(|side| side as u32);
        let content = resting_content(placement, chrome);
        let origin = [chrome.frame[0], chrome.frame[1]];
        let pictures: Vec<(SurfaceId, RectF)> = kept
            .pictures
            .iter()
            .map(|picture| {
                (
                    picture.surface,
                    picture.rect.translate(origin[0], origin[1]),
                )
            })
            .collect();
        let mut tree = SceneTree::new(SceneId(1));
        let mut children = Vec::with_capacity(pictures.len() + 1);
        let mut add = |kind: NodeKind| {
            let id = NodeId(children.len() as u64 + 2);
            tree.upsert_node(SceneNode::new(id, kind)).ok()?;
            children.push(id);
            Some(())
        };
        add(NodeKind::ExternalSurface {
            bounds: content,
            surface_id: SurfaceId(placement.surface_id),
            buffer_id: placement.buffer_id,
            source_rect: rect_of(placement.source_rect),
            opacity: 1.0,
            color_description_id: placement.color_description_id,
        })?;
        for &(picture, rect) in &pictures {
            add(NodeKind::ExternalSurface {
                bounds: rect,
                surface_id: picture,
                buffer_id: 0,
                source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                opacity: 1.0,
                color_description_id: None,
            })?;
        }
        let root = NodeId(1);
        tree.upsert_node(SceneNode::new(
            root,
            NodeKind::Group {
                transform: Transform3D::scale(
                    size[0] as f32 / region.width,
                    size[1] as f32 / region.height,
                    1.0,
                )
                .then(Transform3D::translation(-region.x, -region.y, 0.0)),
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children,
            },
        ))
        .ok()?;
        tree.set_root(Some(root)).ok()?;
        Some(WindowImageScene {
            surface,
            tree,
            size,
            key: WindowImageKey {
                buffer_id: placement.buffer_id,
                source_rect: placement.source_rect,
                color_description_id: placement.color_description_id,
                content,
                region,
                size,
                pictures,
            },
        })
    }

    /// Whether the picture of `window` the renderer holds already shows `scene`; if so,
    /// `output_id` draws it from now on.
    pub(crate) fn holds_window_image(
        &mut self,
        window: u64,
        scene: &WindowImageScene,
        output_id: u32,
    ) -> bool {
        let Some(kept) = self
            .imaged
            .iter_mut()
            .find(|kept| kept.window == window && kept.key == scene.key)
        else {
            return false;
        };
        kept.shown_on.insert(output_id);
        true
    }

    /// Hands `renderer` the picture of `window` drawn from `scene` as `pixels` (straight alpha, as
    /// a renderer returns a frame), which `output_id` draws from now on.
    pub(crate) fn keep_window_image(
        &mut self,
        window: u64,
        scene: WindowImageScene,
        output_id: u32,
        pixels: Arc<Vec<u8>>,
        renderer: &mut SceneRenderer,
    ) -> anyhow::Result<()> {
        renderer.register_external_surface_shared(
            scene.surface,
            scene.size[0],
            scene.size[1],
            pixels,
            SurfaceAlpha::Straight,
        )?;
        let mut shown_on = BTreeSet::from([output_id]);
        self.imaged.retain(|kept| {
            if kept.surface == scene.surface {
                // The same surface, now showing another picture.
                shown_on.extend(kept.shown_on.iter().copied());
                false
            } else {
                true
            }
        });
        self.imaged.push(Imaged {
            surface: scene.surface,
            window,
            key: scene.key,
            shown_on,
        });
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn window_image_count(&self) -> usize {
        self.imaged.len()
    }

    fn shown_on(&self, window: u64, output_id: u32) -> Option<&Pictured> {
        self.pictured
            .iter()
            .find(|kept| kept.window == window && kept.shown_on.contains(&output_id))
    }

    /// All that is painted of `chrome`'s window on `output_id` while it is
    /// bent, where the window rests: its title bar, ring and shadow.
    pub(crate) fn reach(&self, chrome: &SurfaceWindowChrome, output_id: u32) -> Option<RectF> {
        let kept = self.shown_on(chrome.window, output_id)?;
        Some(kept.covers.translate(chrome.frame[0], chrome.frame[1]))
    }

    /// Whether every picture of `chrome`'s window can be bent through
    /// `lattice`, so that none is missing beside the others.
    pub(crate) fn bends(
        &self,
        chrome: &SurfaceWindowChrome,
        lattice: &SurfaceDeformLattice,
        deform: &SurfaceDeform,
        output_id: u32,
    ) -> bool {
        self.bent(chrome, lattice, deform, output_id).is_some()
    }

    #[cfg(test)]
    pub(crate) fn picture_count(&self) -> usize {
        self.pictured.iter().map(|kept| kept.pictures.len()).sum()
    }

    /// The scales of the pictures `output_id` may draw of `window`.
    #[cfg(test)]
    pub(crate) fn scale_on(&self, window: u64, output_id: u32) -> Vec<f32> {
        self.pictured
            .iter()
            .filter(|kept| kept.window == window && kept.shown_on.contains(&output_id))
            .map(|kept| kept.scale)
            .collect()
    }

    /// How many pictures were painted so far.
    #[cfg(test)]
    pub(crate) fn painted(&self) -> u64 {
        self.next_surface
    }

    /// Draws every window's chrome right above the window in `composed`, which
    /// already holds the frame's surfaces, each under one of the ids
    /// `drawn_as(index)` names. Does nothing while every window stands where
    /// its chrome was composed.
    pub(crate) fn carry(
        &self,
        composed: &mut SceneTree,
        placements: &[CompositedSurfacePlacement],
        lattices: &[SurfaceDeformLattice],
        output_id: u32,
        drawn_as: impl Fn(usize) -> [NodeId; 3],
    ) -> Result<(), String> {
        if !placements.iter().any(is_carried) {
            return Ok(());
        }
        let nodes = NODE_BASE..NODE_BASE + NODE_STRIDE * placements.len() as u64;
        if composed
            .nodes()
            .range(NodeId(nodes.start)..NodeId(nodes.end))
            .next()
            .is_some()
        {
            return Err("the scene already uses a carried title bar's node id".to_owned());
        }
        let too_big = |error: SceneError| format!("the title bars do not fit the frame: {error}");
        let Some(mut root) = composed.node(DESKTOP_ROOT).cloned() else {
            return Ok(());
        };
        let NodeKind::Group { children, .. } = &mut root.kind else {
            return Ok(());
        };
        let mut taken = BTreeSet::new();
        for (index, placement) in placements.iter().enumerate() {
            let Some(chrome) = &placement.chrome else {
                continue;
            };
            let groups: Vec<NodeId> = chrome_groups(composed, chrome.window)
                .filter(|group| !taken.contains(group))
                .collect();
            if groups.is_empty() {
                continue;
            }
            // Its window effect draws it, in the picture of the whole window it reads.
            if window_image_surface(placement).is_some() {
                taken.extend(groups);
                continue;
            }
            // Over all that belongs to the window's own tree of surfaces, and
            // under its popups.
            let last = placements[index + 1..]
                .iter()
                .take_while(|next| {
                    next.layer == CompositedSurfaceLayer::Window && next.chrome.is_none()
                })
                .count();
            let Some(place) = (index..=index + last)
                .rev()
                .flat_map(&drawn_as)
                .find_map(|id| children.iter().position(|child| *child == id))
            else {
                continue;
            };
            let id = |part: u64| NodeId(NODE_BASE + NODE_STRIDE * index as u64 + part);
            let (transform, held, clip) = match &placement.deform {
                Some(deform) => {
                    // A bend its title bar cannot follow is taken off a window before this.
                    let bent = lattices
                        .get(usize::from(deform.lattice_index))
                        .and_then(|lattice| self.bent(chrome, lattice, deform, output_id))
                        .ok_or("a bent window's title bar is not pictured")?;
                    let mut meshes = Vec::with_capacity(bent.len());
                    for (part, mesh) in (1..).zip(bent) {
                        composed
                            .upsert_node(SceneNode::new(id(part), mesh))
                            .map_err(too_big)?;
                        meshes.push(id(part));
                    }
                    // Bent meshes are already in desktop space (identity transform), so `clip`
                    // applies directly in desktop coordinates.
                    (
                        Transform3D::IDENTITY,
                        meshes,
                        chrome.clip.map(|r| ClipShape::Rect(rect_of(r))),
                    )
                }
                None => {
                    let at = [0, 1].map(|axis| {
                        chrome.pivot[axis] * (1.0 - chrome.scale[axis]) + chrome.translation[axis]
                    });
                    let moved = Transform3D::translation(at[0], at[1], 0.0)
                        .then(Transform3D::scale(chrome.scale[0], chrome.scale[1], 1.0));
                    // `NodeKind::Group::clip` is evaluated in local space before `transform`, so
                    // map the desktop-space clip rect back through the inverse transform so the
                    // evaluated world clip matches `chrome.clip` exactly.
                    (
                        moved,
                        groups.clone(),
                        chrome.clip.map(|r| ClipShape::Rect(unmoved(chrome, r))),
                    )
                }
            };
            taken.extend(groups);
            composed
                .upsert_node(SceneNode::new(
                    id(0),
                    NodeKind::Group {
                        transform,
                        clip,
                        opacity: chrome.opacity.unwrap_or(placement.opacity),
                        tile_cache: TileCacheHint::Dynamic,
                        children: held,
                    },
                ))
                .map_err(too_big)?;
            children.insert(place + 1, id(0));
        }
        // A glint on a title bar runs where that was composed: it waits until
        // every window stands there again.
        children.retain(|child| *child != LIVE_TITLE_LAYER);
        composed.upsert_node(root).map_err(too_big)?;
        for layer in [VEIL_LAYER, CHROME_LAYER] {
            let Some(mut node) = composed.node(layer).cloned() else {
                continue;
            };
            let NodeKind::Group {
                children,
                tile_cache,
                ..
            } = &mut node.kind
            else {
                continue;
            };
            children.retain(|child| !taken.contains(child));
            *tile_cache = TileCacheHint::Dynamic;
            composed.upsert_node(node).map_err(too_big)?;
        }
        Ok(())
    }

    /// The prepared pictures of `chrome`'s window, bent as `deform` bends its
    /// surface.
    fn bent(
        &self,
        chrome: &SurfaceWindowChrome,
        lattice: &SurfaceDeformLattice,
        deform: &SurfaceDeform,
        output_id: u32,
    ) -> Option<Vec<NodeKind>> {
        self.shown_on(chrome.window, output_id)?
            .pictures
            .iter()
            .map(|picture| {
                let (sampled, flat) = GenericDeformLattice::from_control_lattice(
                    ControlLattice {
                        columns: usize::from(lattice.lattice[0]),
                        rows: usize::from(lattice.lattice[1]),
                        smooth: lattice.smooth,
                        offsets: &lattice.offsets,
                        shade: &lattice.shade,
                    },
                    rect_of(lattice.frame),
                    picture.rect.translate(chrome.frame[0], chrome.frame[1]),
                    deform.scale,
                    deform.pivot,
                    deform.translation,
                )
                .ok()?;
                sampled.to_mesh_node(flat, picture.surface).ok()
            })
            .collect()
    }
}
