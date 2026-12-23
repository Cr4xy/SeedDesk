//! Rasterizes `seeddesk-ui`'s compiled-in fonts at device pixels while keeping APIs in logical
//! pixels so layouts stay fixed across monitor scales; the terminal cell painter remains separate.
//! Sizes quantize to 1/20th of a buffer pixel with a bounded glyph cache so slow canvas zooms do
//! not leak an entry per frame.

use seeddesk_ui::text_layout::{
    self, fonts, Affinity, Caret, Direction, FaceId, FontFace, LineLayout, OwnedFace,
    PositionedGlyph,
};
use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use seeddesk_ui::appearance::theme::{Face, FaceRole};

use crate::canvas::Canvas;
use crate::geom::Rect;

pub const ELLIPSIS: char = '\u{2026}';
pub const BULLET: char = '\u{2022}';

/// Matches the Mutator's synthesized bold ratio so weight grows without shifting metrics.
const BOLD_SMEAR: f32 = 0.045;

/// Widen an alpha glyph mask horizontally by `smear` columns using a sliding
/// maximum per row so anti-aliased strokes grow cleanly without double-blending.
fn embolden_mask(mask: &[u8], width: usize, height: usize, smear: usize) -> Vec<u8> {
    let widened_width = width + smear;
    let mut out = vec![0u8; widened_width * height];
    for row in 0..height {
        let src = &mask[row * width..(row + 1) * width];
        let dst = &mut out[row * widened_width..(row + 1) * widened_width];
        for (col, slot) in dst.iter_mut().enumerate() {
            let start = col.saturating_sub(smear);
            let end = col.min(width - 1);
            *slot = src[start..=end].iter().copied().max().unwrap_or(0);
        }
    }
    out
}

/// How many glyphs, at every size together, are kept ready to draw again. A
/// canvas zoomed slowly from end to end passes through many sizes, and without
/// a ceiling the cache would be a leak with a long fuse.
const MAX_CACHED_GLYPHS: usize = 4096;
static NEXT_FALLBACK_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ink {
    pub colour: u32,
    pub alpha: f64,
}

impl Ink {
    pub const fn solid(colour: u32) -> Self {
        Self { colour, alpha: 1.0 }
    }

    pub const fn faded(colour: u32, alpha: f64) -> Self {
        Self { colour, alpha }
    }
}

/// Box alignment: `Start` and `End` mirror with `seeddesk_locale::presentation::layout_direction`
/// (RTL), while `Left` and `Right` remain physical.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Centre,
    Right,
    Start,
    End,
}

impl Align {
    #[must_use]
    pub fn physical(self) -> Self {
        let mirrored = seeddesk_locale::presentation::layout_direction().is_right_to_left();
        match self {
            Self::Start if mirrored => Self::Right,
            Self::End if mirrored => Self::Left,
            Self::Start => Self::Left,
            Self::End => Self::Right,
            fixed => fixed,
        }
    }
}

const MAX_CACHED_MASK_BYTES: usize = 8 * 1024 * 1024;
/// Layout LRU ceiling per `Text`: 2048 entries / 4 MiB keeps a full tall-screen table (hundreds of
/// distinct strings/frame) plus scroll history hot without thrashing while growing lazily from
/// zero.
const MAX_CACHED_LAYOUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHED_LAYOUTS: usize = 2048;
const LEGACY_BASE: u64 = 0xffff_ffff_0000_0000;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    bundled: bool,
    face: FaceId,
    glyph: u16,
    size: u32,
    role: u8,
    scale: i32,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LayoutLookup<'a> {
    bundled: bool,
    face: FaceId,
    fallback_face: Option<Face>,
    size: u32,
    role: u8,
    scale: i32,
    direction: u8,
    language: Option<&'a str>,
    preferred_han: Option<&'a str>,
    text: &'a str,
}
struct LayoutEntry {
    bundled: bool,
    face: FaceId,
    fallback_face: Option<Face>,
    size: u32,
    role: u8,
    scale: i32,
    direction: u8,
    language: Option<Box<str>>,
    preferred_han: Option<Box<str>>,
    text: Box<str>,
    hash: u64,
    layout: Arc<LineLayout>,
    bytes: usize,
    hash_next: Option<usize>,
    lru_prev: Option<usize>,
    lru_next: Option<usize>,
}
impl LayoutEntry {
    fn matches(&self, lookup: &LayoutLookup<'_>) -> bool {
        self.bundled == lookup.bundled
            && self.face == lookup.face
            && self.fallback_face == lookup.fallback_face
            && self.size == lookup.size
            && self.role == lookup.role
            && self.scale == lookup.scale
            && self.direction == lookup.direction
            && self.language.as_deref() == lookup.language
            && self.preferred_han.as_deref() == lookup.preferred_han
            && &*self.text == lookup.text
    }
}
#[derive(Default)]
struct LayoutCache {
    slots: Vec<Option<LayoutEntry>>,
    free: Vec<usize>,
    buckets: Vec<Option<usize>>,
    len: usize,
    lru_head: Option<usize>,
    lru_tail: Option<usize>,
    hasher: RandomState,
    bytes: usize,
    builds: usize,
}
impl LayoutCache {
    fn clear(&mut self) {
        self.slots.clear();
        self.free.clear();
        self.buckets.clear();
        self.len = 0;
        self.lru_head = None;
        self.lru_tail = None;
        self.bytes = 0;
    }
    fn hash_lookup(&self, lookup: &LayoutLookup<'_>) -> u64 {
        self.hasher.hash_one(lookup)
    }
    fn find_slot(&self, lookup: &LayoutLookup<'_>, hash: u64) -> Option<usize> {
        if self.buckets.is_empty() {
            return None;
        }
        let mask = self.buckets.len() - 1;
        let mut current = self.buckets[(hash as usize) & mask];
        while let Some(index) = current {
            let entry = self.slots[index].as_ref().expect("bucket slot occupied");
            if entry.hash == hash && entry.matches(lookup) {
                return Some(index);
            }
            current = entry.hash_next;
        }
        None
    }
    fn get(&mut self, lookup: &LayoutLookup<'_>) -> Option<Arc<LineLayout>> {
        if self.len == 0 {
            return None;
        }
        let hash = self.hash_lookup(lookup);
        let index = self.find_slot(lookup, hash)?;
        let line = self.slots[index]
            .as_ref()
            .expect("matched slot occupied")
            .layout
            .clone();
        self.touch(index);
        Some(line)
    }
    fn touch(&mut self, index: usize) {
        if self.lru_tail == Some(index) {
            return;
        }
        let (prev, next) = {
            let entry = self.slots[index].as_ref().expect("lru slot occupied");
            (entry.lru_prev, entry.lru_next)
        };
        if let Some(prev) = prev {
            self.slots[prev]
                .as_mut()
                .expect("prev slot occupied")
                .lru_next = next;
        } else {
            self.lru_head = next;
        }
        if let Some(next) = next {
            self.slots[next]
                .as_mut()
                .expect("next slot occupied")
                .lru_prev = prev;
        } else {
            self.lru_tail = prev;
        }
        let old_tail = self.lru_tail;
        {
            let entry = self.slots[index].as_mut().expect("lru slot occupied");
            entry.lru_prev = old_tail;
            entry.lru_next = None;
        }
        if let Some(tail) = old_tail {
            self.slots[tail]
                .as_mut()
                .expect("tail slot occupied")
                .lru_next = Some(index);
        } else {
            self.lru_head = Some(index);
        }
        self.lru_tail = Some(index);
    }
    fn evict_lru(&mut self) -> bool {
        let Some(index) = self.lru_head else {
            return false;
        };
        let (hash, hash_next, lru_next) = {
            let entry = self.slots[index].as_ref().expect("head slot occupied");
            (entry.hash, entry.hash_next, entry.lru_next)
        };
        self.lru_head = lru_next;
        if let Some(next) = lru_next {
            self.slots[next]
                .as_mut()
                .expect("next slot occupied")
                .lru_prev = None;
        } else {
            self.lru_tail = None;
        }
        let bucket = (hash as usize) & (self.buckets.len() - 1);
        if self.buckets[bucket] == Some(index) {
            self.buckets[bucket] = hash_next;
        } else {
            let mut current = self.buckets[bucket];
            while let Some(cur) = current {
                let entry = self.slots[cur].as_mut().expect("chain slot occupied");
                if entry.hash_next == Some(index) {
                    entry.hash_next = hash_next;
                    break;
                }
                current = entry.hash_next;
            }
        }
        let old = self.slots[index].take().expect("evicted slot occupied");
        self.bytes -= old.bytes;
        self.len -= 1;
        self.free.push(index);
        true
    }
    fn grow_buckets_if_needed(&mut self) {
        if !self.buckets.is_empty() && (self.len + 1) * 4 <= self.buckets.len() * 3 {
            return;
        }
        let new_cap = if self.buckets.is_empty() {
            64
        } else {
            self.buckets.len() * 2
        };
        let mut buckets = vec![None; new_cap];
        let mask = new_cap - 1;
        let mut current = self.lru_head;
        while let Some(index) = current {
            let entry = self.slots[index].as_mut().expect("live slot occupied");
            let bucket = (entry.hash as usize) & mask;
            entry.hash_next = buckets[bucket];
            buckets[bucket] = Some(index);
            current = entry.lru_next;
        }
        self.buckets = buckets;
    }
    fn insert(&mut self, lookup: LayoutLookup<'_>, layout: Arc<LineLayout>, bytes: usize) {
        if bytes > MAX_CACHED_LAYOUT_BYTES {
            return;
        }
        let hash = self.hash_lookup(&lookup);
        if let Some(index) = self.find_slot(&lookup, hash) {
            let old_bytes = {
                let entry = self.slots[index].as_mut().expect("matched slot occupied");
                let old_bytes = entry.bytes;
                entry.layout = layout;
                entry.bytes = bytes;
                old_bytes
            };
            self.bytes = self.bytes - old_bytes + bytes;
            self.touch(index);
            while self.bytes > MAX_CACHED_LAYOUT_BYTES && self.len > 1 {
                if !self.evict_lru() {
                    break;
                }
            }
            return;
        }
        while self.len >= MAX_CACHED_LAYOUTS || self.bytes + bytes > MAX_CACHED_LAYOUT_BYTES {
            if !self.evict_lru() {
                break;
            }
        }
        self.grow_buckets_if_needed();
        let index = self.free.pop().unwrap_or_else(|| {
            let index = self.slots.len();
            self.slots.push(None);
            index
        });
        let bucket = (hash as usize) & (self.buckets.len() - 1);
        let hash_next = self.buckets[bucket];
        let old_tail = self.lru_tail;
        self.slots[index] = Some(LayoutEntry {
            bundled: lookup.bundled,
            face: lookup.face,
            fallback_face: lookup.fallback_face,
            size: lookup.size,
            role: lookup.role,
            scale: lookup.scale,
            direction: lookup.direction,
            language: lookup.language.map(Box::<str>::from),
            preferred_han: lookup.preferred_han.map(Box::<str>::from),
            text: Box::<str>::from(lookup.text),
            hash,
            layout,
            bytes,
            hash_next,
            lru_prev: old_tail,
            lru_next: None,
        });
        self.buckets[bucket] = Some(index);
        if let Some(tail) = old_tail {
            self.slots[tail]
                .as_mut()
                .expect("tail slot occupied")
                .lru_next = Some(index);
        } else {
            self.lru_head = Some(index);
        }
        self.lru_tail = Some(index);
        self.len += 1;
        self.bytes += bytes;
    }
    #[cfg(test)]
    fn entries(&self) -> impl Iterator<Item = &LayoutEntry> {
        self.slots.iter().flatten()
    }
}

fn preferred_han() -> Option<&'static str> {
    seeddesk_locale::presentation::chinese_characters().shaping_language()
}

static OWN_SHAPE_SANS: OnceLock<Option<FontFace<'static>>> = OnceLock::new();
static OWN_SHAPE_MONO: OnceLock<Option<FontFace<'static>>> = OnceLock::new();
static SHAPED: [OnceLock<Option<FontFace<'static>>>; Face::DRAWN.len()] =
    [const { OnceLock::new() }; Face::DRAWN.len()];
fn shaped(face: Face) -> Option<&'static FontFace<'static>> {
    if matches!(face, Face::DejavuSans | Face::DejavuSansMono) {
        let (slot, bytes) = if face == Face::DejavuSans {
            (
                &OWN_SHAPE_SANS,
                seeddesk_ui::appearance::InterfaceFont::Sans.bytes(),
            )
        } else {
            (
                &OWN_SHAPE_MONO,
                seeddesk_ui::appearance::MonospaceFont::Regular.bytes(),
            )
        };
        return slot
            .get_or_init(|| FontFace::from_bytes(fonts::identity(bytes, 0), bytes, 0))
            .as_ref();
    }
    let bytes = face
        .proportional_bytes()
        .or_else(|| face.monospace_bytes())?;
    SHAPED[face.drawn_index()?]
        .get_or_init(|| FontFace::from_bytes(fonts::identity(bytes, 0), bytes, 0))
        .as_ref()
}

/// A proportional face window text may be set in: DejaVu Sans, or a
/// proportional face a theme names. Kept apart from [`monospace_face`], so an
/// app that sets no code compiles in no monospace face.
fn proportional_face(face: Face) -> Option<&'static FontFace<'static>> {
    if face == Face::DejavuSans || face.proportional_bytes().is_some() {
        shaped(face)
    } else {
        None
    }
}

/// Parses the chosen monospace face once per process (returning `None` for `Face::Original`,
/// non-monospace, or invalid bytes).
/// Fixed-grid apps (editors, terminals) use this with `text_layout::raster::rasterize` so columns
/// follow the theme's code face.
pub fn monospace_face(face: Face) -> Option<&'static FontFace<'static>> {
    if face == Face::DejavuSansMono || face.monospace_bytes().is_some() {
        shaped(face)
    } else {
        None
    }
}

/// Process-wide cache of parsed `Text::for_content` faces; bounded to compiled-in fonts so `Text`
/// can borrow them for `'static`.
type ContentFace = &'static FontFace<'static>;
static CONTENT_FACES: Mutex<Vec<(&'static [u8], ContentFace)>> = Mutex::new(Vec::new());

fn content_face(bytes: &'static [u8]) -> Result<ContentFace, String> {
    let mut faces = CONTENT_FACES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, face)) = faces.iter().find(|(known, _)| std::ptr::eq(*known, bytes)) {
        return Ok(*face);
    }
    let shape = FontFace::from_bytes(fonts::identity(bytes, 0), bytes, 0)
        .ok_or("the face could not be read")?;
    let face: ContentFace = Box::leak(Box::new(shape));
    faces.push((bytes, face));
    Ok(face)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Glyph {
    pub mask: Vec<u8>,
    pub width: i32,
    pub height: i32,
    pub left: i32,
    /// How far below the baseline the mask's top row stands, which for a
    /// letter standing on the line is a negative number.
    pub top: i32,
    /// How far the pen moves past the glyph, in the destination's pixels.
    pub advance: f32,
    /// Premultiplied RGBA color-glyph pixels sharing `mask`'s dimensions (which holds their alpha).
    pub color: Option<Vec<u8>>,
}

pub trait Fallback: Send {
    /// `character` rasterized at `size` buffer pixels, or nothing when this
    /// cannot draw it either. Results are cached: install a new fallback with
    /// [`Text::with_fallback`] when its font configuration changes.
    fn glyph(&self, character: char, size: f32) -> Option<Glyph>;
    /// Must not scan text or rasterize; metrics and coverage must match `self` until replaced.
    fn snapshot(&self) -> Option<Arc<dyn Fallback + Sync>> {
        None
    }
}

pub struct Text {
    role: FaceRole,
    faces: fn(Face) -> Option<&'static FontFace<'static>>,
    /// The face window text is set in while the person keeps the desktop's
    /// original interface font, when an app's original is not `own_shape`.
    original_shape: Option<FontFace<'static>>,
    /// The face this text is drawn in where nobody chose another: DejaVu
    /// Sans, or DejaVu Sans Mono for [`Text::monospace`]. Content text is
    /// always drawn in it.
    own_shape: &'static FontFace<'static>,
    extra_faces: Vec<FontFace<'static>>,
    fallback: Option<Box<dyn Fallback>>,
    fallback_id: u64,
    glyphs: RefCell<HashMap<GlyphKey, Arc<Glyph>>>,
    mask_bytes: Cell<usize>,
    layouts: RefCell<LayoutCache>,
    /// How many buffer pixels make one logical pixel on the output this window
    /// is on. Glyphs are rasterized at the logical size times this.
    scale: Cell<i32>,
}

impl Text {
    fn effective_role(&self, role: FaceRole) -> FaceRole {
        if self.role == FaceRole::Monospace {
            FaceRole::Monospace
        } else {
            role
        }
    }

    fn bundled_face(&self, role: Option<FaceRole>) -> Option<OwnedFace> {
        let role = role.map(|role| self.effective_role(role))?;
        seeddesk_ui::appearance::theme::current_bundle_face(role)
    }

    fn with_primary_face<R>(
        &self,
        role: Option<FaceRole>,
        f: impl FnOnce(&FontFace<'_>) -> R,
    ) -> R {
        if let Some(bundled) = self.bundled_face(role) {
            if let Some(face) = bundled.face() {
                return f(&face);
            }
        }
        let primary = role.map_or(self.own_shape, |role| self.shape_of(self.chosen(role)));
        f(primary)
    }

    fn with_layout_faces<R>(
        &self,
        role: Option<FaceRole>,
        f: impl FnOnce(&[FontFace<'_>]) -> R,
    ) -> R {
        let bundled = self.bundled_face(role);
        let primary = role.map_or(self.own_shape, |role| self.shape_of(self.chosen(role)));
        let mut faces: Vec<FontFace<'_>> = Vec::with_capacity(8);
        if let Some(bundled_face) = bundled.as_ref().and_then(OwnedFace::face) {
            faces.push(bundled_face);
        }
        if faces.first().map(|face| face.id) != Some(primary.id) {
            faces.push(primary.clone());
        }
        if !faces.iter().any(|face| face.id == self.own_shape.id) {
            faces.push(self.own_shape.clone());
        }
        if let Some(original) = &self.original_shape {
            if !faces.iter().any(|face| face.id == original.id) {
                faces.push(original.clone());
            }
        }
        faces.extend(self.extra_faces.iter().cloned());
        if self.fallback.is_none() {
            faces.extend(fonts::fallbacks());
        }
        f(&faces)
    }

    /// The face `role` text is set in now. A monospace text sets its headings
    /// and numerals in its monospace face too, so its columns stay lined up.
    fn chosen(&self, role: FaceRole) -> Face {
        seeddesk_ui::appearance::face(self.effective_role(role))
    }
    fn font_of(&self, face: Face) -> &FontFace<'static> {
        match face {
            Face::Original => self.original_shape.as_ref().unwrap_or(self.own_shape),
            face => (self.faces)(face).unwrap_or(self.own_shape),
        }
    }
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            role: FaceRole::Interface,
            faces: proportional_face,
            original_shape: None,
            own_shape: proportional_face(Face::DejavuSans)
                .ok_or("the compiled-in font could not be read")?,
            extra_faces: Vec::new(),
            fallback: None,
            fallback_id: 0,
            glyphs: RefCell::new(HashMap::new()),
            mask_bytes: Cell::new(0),
            layouts: RefCell::new(LayoutCache::default()),
            scale: Cell::new(1),
        })
    }

    /// Like `new`, but uses `original` instead of DejaVu Sans while the user keeps the desktop's
    /// `Face::Original` interface font (e.g. terminals).
    /// Returns an error if either font fails to parse.
    pub fn with_original(original: &'static [u8]) -> Result<Self, String> {
        let mut text = Self::new()?;
        text.original_shape = Some(
            FontFace::from_bytes(fonts::identity(original, 0), original, 0)
                .ok_or("the original face could not be read")?,
        );
        Ok(text)
    }

    #[must_use]
    pub fn with_fallback(mut self, fallback: impl Fallback + 'static) -> Self {
        self.fallback = Some(Box::new(fallback));
        self.fallback_id = NEXT_FALLBACK_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("text fallback identity exhausted");
        self.glyphs.borrow_mut().clear();
        self.mask_bytes.set(0);
        self.layouts.borrow_mut().clear();
        self
    }

    pub fn monospace() -> Result<Self, String> {
        Ok(Self {
            role: FaceRole::Monospace,
            faces: monospace_face,
            original_shape: None,
            own_shape: monospace_face(Face::DejavuSansMono)
                .ok_or("the compiled-in monospace font could not be read")?,
            extra_faces: Vec::new(),
            fallback: None,
            fallback_id: 0,
            glyphs: RefCell::new(HashMap::new()),
            mask_bytes: Cell::new(0),
            layouts: RefCell::new(LayoutCache::default()),
            scale: Cell::new(1),
        })
    }

    /// Shapes `content_layout_line` in `bytes` while interface lines still follow the theme.
    /// Each `bytes` slice is parsed once and retained for the process lifetime, so only compiled-in
    /// fonts should be passed.
    pub fn for_content(bytes: &'static [u8]) -> Result<Self, String> {
        let shape = content_face(bytes)?;
        Ok(Self {
            own_shape: shape,
            ..Self::new()?
        })
    }

    /// Derived `Text` for editable/hit-tested numerals using the theme's numerals face (or
    /// monospace if `self` is monospace, keeping columns aligned).
    /// Copies current scale without sharing later scale changes, glyph cache, or fallback.
    #[must_use]
    pub fn numerals(&self) -> Self {
        Self {
            role: if self.role == FaceRole::Monospace {
                FaceRole::Monospace
            } else {
                FaceRole::Display
            },
            faces: self.faces,
            original_shape: self.original_shape.clone(),
            own_shape: self.own_shape,
            extra_faces: self.extra_faces.clone(),
            fallback: None,
            fallback_id: 0,
            glyphs: RefCell::new(HashMap::new()),
            mask_bytes: Cell::new(0),
            layouts: RefCell::new(LayoutCache::default()),
            scale: Cell::new(self.scale.get()),
        }
    }

    /// Configuration key for interface lines; equivalent temporary `Text` values share a key
    /// without relying on pointer identity.
    /// Installing an opaque scalar fallback produces a distinct key.
    pub fn layout_key(&self) -> u64 {
        self.layout_key_as(Some(self.role))
    }
    /// The font configuration used by content, independent of interface
    /// theme and screen scale. A host also keys any transform it applies.
    pub fn content_layout_key(&self) -> u64 {
        self.layout_key_as(None)
    }
    fn layout_key_as(&self, role: Option<FaceRole>) -> u64 {
        let mut key = std::collections::hash_map::DefaultHasher::new();
        self.own_shape.id.hash(&mut key);
        self.original_shape
            .as_ref()
            .map(|face| face.id)
            .hash(&mut key);
        self.bundled_face(role).is_some().hash(&mut key);
        self.with_primary_face(role, |face| face.id).hash(&mut key);
        role.map(|r| self.chosen(r)).hash(&mut key);
        role.map_or(u8::MAX, |r| r as u8).hash(&mut key);
        role.map_or(1, |_| self.scale.get()).hash(&mut key);
        self.extra_faces.len().hash(&mut key);
        for face in &self.extra_faces {
            face.id.hash(&mut key);
        }
        self.fallback_id.hash(&mut key);
        key.finish()
    }

    pub fn can_draw(&self, string: &str) -> bool {
        self.layout_line(string, 12.0)
            .glyphs
            .iter()
            .all(|g| g.glyph != 0 || g.face.0 & LEGACY_BASE == LEGACY_BASE)
    }

    /// Follow the output this window is on. The glyphs already rasterized stay
    /// cached under their own sizes, so moving back and forth between two
    /// monitors rasterizes each size once.
    pub fn set_scale(&self, scale: i32) {
        self.scale.set(scale.max(1));
    }

    #[must_use]
    pub fn scale(&self) -> i32 {
        self.scale.get()
    }

    /// The face [`Text::measure`] sets this text in now: the theme or the
    /// person can change it, and a width measured in one face says nothing
    /// about another.
    #[must_use]
    pub fn measured_face(&self) -> Face {
        self.chosen(self.role)
    }

    /// Exact active primary [`FaceId`] (including any verified theme bundle font),
    /// for caches that need invalidation when a theme switches bundled fonts
    /// without changing its closed [`Face`] enum.
    #[must_use]
    pub fn measured_face_id(&self) -> FaceId {
        self.with_primary_face(Some(self.role), |face| face.id)
    }

    #[must_use]
    pub fn heading(&self) -> Voice<'_> {
        Voice {
            text: self,
            role: FaceRole::Heading,
            language: None.into(),
            bold: false,
        }
    }

    /// Lines of this text drawn with synthesized bold weight without changing
    /// glyph advances, so wrapping and selection match the unbolded face.
    #[must_use]
    pub fn bold(&self) -> Voice<'_> {
        Voice {
            text: self,
            role: self.role,
            language: None.into(),
            bold: true,
        }
    }

    /// Numerals read at a glance — a clock, a stopwatch's face, a reading —
    /// in the theme's face for them.
    #[must_use]
    pub fn display(&self) -> Voice<'_> {
        Voice {
            text: self,
            role: FaceRole::Display,
            language: None.into(),
            bold: false,
        }
    }

    /// This text's own face, setting text that declares its `language`
    /// (BCP 47, such as a document's `lang`): see [`Voice::declared`].
    pub fn declared<'a>(&'a self, language: Option<&'a str>) -> Voice<'a> {
        Voice {
            text: self,
            role: self.role,
            language: language.into(),
            bold: false,
        }
    }

    /// How far apart two lines of this size sit, in logical pixels.
    pub fn line_height(&self, size: f32) -> i32 {
        self.line_height_as(Some(self.role), size)
    }

    fn line_height_as(&self, role: Option<FaceRole>, size: f32) -> i32 {
        let metrics = if let Some(bundled) = self.bundled_face(role) {
            bundled.line_metrics(size)
        } else {
            role.map_or(self.own_shape, |r| self.font_of(self.chosen(r)))
                .line_metrics(size)
        };
        metrics
            .map_or_else(
                || round(size * 1.3),
                |line| round(line.ascent - line.descent + line.line_gap),
            )
            .max(1)
    }

    pub fn centred_baseline(&self, area: Rect, size: f32) -> i32 {
        self.centred_baseline_as(Some(self.role), area, size)
    }

    fn centred_baseline_as(&self, role: Option<FaceRole>, area: Rect, size: f32) -> i32 {
        let metrics = if let Some(bundled) = self.bundled_face(role) {
            bundled.line_metrics(size)
        } else {
            role.map_or(self.own_shape, |r| self.font_of(self.chosen(r)))
                .line_metrics(size)
        };
        let (ascent, descent) = metrics.map_or((size * 0.8, -size * 0.2), |line| {
            (line.ascent, line.descent)
        });
        // `descent` is negative, so the drawn height is ascent - descent.
        let height = ascent - descent;
        area.y + round((f64_from(area.height) as f32 - height) / 2.0 + ascent)
    }

    fn shape_of(&self, face: Face) -> &FontFace<'static> {
        if face == Face::Original {
            self.original_shape.as_ref().unwrap_or(self.own_shape)
        } else {
            shaped(face).unwrap_or(self.own_shape)
        }
    }

    /// Add an immutable OpenType fallback without eagerly expanding outlines.
    pub fn with_face_fallback(mut self, bytes: &'static [u8], index: u32) -> Result<Self, String> {
        self.extra_faces.push(
            FontFace::from_bytes(fonts::identity(bytes, index), bytes, index)
                .ok_or("the fallback face could not be read")?,
        );
        self.layouts.get_mut().clear();
        Ok(self)
    }

    pub fn layout_line(&self, text: &str, size: f32) -> Arc<LineLayout> {
        self.layout_line_with(text, size, Direction::Auto, None)
    }
    /// Direction and OpenType language are independent of UI language: without an explicit
    /// `language`, Han glyph forms follow kana/Hangul in the text, then Language & Region
    /// preference.
    pub fn layout_line_with(
        &self,
        text: &str,
        size: f32,
        direction: Direction,
        language: Option<&str>,
    ) -> Arc<LineLayout> {
        self.layout_as(Some(self.role), text, size, direction, language, true)
    }

    /// Like `layout_line`, bypassing lookup and retention in `Text`'s LRU so sensitive revealed
    /// text is not retained beyond the returned `Arc`.
    pub fn layout_uncached_line(&self, text: &str, size: f32) -> Arc<LineLayout> {
        self.layout_as(Some(self.role), text, size, Direction::Auto, None, false)
    }

    /// Detached shaping snapshot matching `layout_uncached_line` for worker threads; returns `None`
    /// if a scalar fallback cannot provide an immutable snapshot.
    /// Faces borrow compiled-in bytes without copying source or glyphs.
    pub fn line_shaper(&self, size: f32) -> Option<LineShaper> {
        self.line_shaper_as(Some(self.role), size)
    }
    /// Detached inputs for exactly [`Self::content_layout_line`]. Content
    /// keeps its own face and native size before a host applies a transform.
    pub fn content_line_shaper(&self, size: f32) -> Option<LineShaper> {
        self.line_shaper_as(None, size)
    }
    fn line_shaper_as(&self, role: Option<FaceRole>, size: f32) -> Option<LineShaper> {
        let scale = role.map_or(1, |_| self.scale.get());
        let fallback = match &self.fallback {
            Some(fallback) => Some(Box::new(FallbackSnapshot {
                provider: fallback.snapshot()?,
                metrics: Mutex::new(HashMap::new()),
            })),
            None => None,
        };
        let bundled = self.bundled_face(role);
        let primary = role.map_or(self.own_shape, |r| self.shape_of(self.chosen(r)));
        let mut faces: Vec<OwnedFace> = Vec::with_capacity(8);
        if let Some(bundled) = bundled {
            faces.push(bundled);
        }
        for face in self.layout_faces(primary) {
            if !faces.iter().any(|existing| existing.id() == face.id) {
                faces.push(OwnedFace::from_static_face(&face));
            }
        }
        Some(LineShaper {
            faces,
            pixels: layout_pixels(size, scale),
            raster_scale: scale,
            output_scale: 1.0,
            fallback,
            preferred_han: preferred_han(),
        })
    }

    /// Content uses this Text's own face and ignores the theme and screen scale.
    pub fn content_layout_line(&self, text: &str, size: f32) -> Arc<LineLayout> {
        self.layout_as(None, text, size, Direction::Auto, None, true)
    }

    /// Resolves `id` to a `Send + Sync` `FontFace<'static>` borrowing compiled-in bytes without
    /// copying or borrowing `Text` caches; stays valid after theme changes or `Text` drop.
    /// Returns `None` for opaque legacy scalar fallbacks.
    pub fn layout_face(&self, id: FaceId) -> Option<FontFace<'static>> {
        std::iter::once(self.own_shape)
            .chain(self.original_shape.iter())
            .chain(self.extra_faces.iter())
            .find(|face| face.id == id)
            .cloned()
            .or_else(|| {
                SHAPED
                    .iter()
                    .find_map(|slot| slot.get()?.as_ref().filter(|face| face.id == id).cloned())
            })
            .or_else(|| fonts::face(id).cloned())
    }

    /// Snapshots configured and already-parsed theme `FontFace`s (cost O(faces), retain per config)
    /// so old layouts resolve after theme changes without changing fallback order.
    /// Opaque legacy scalar fallbacks are excluded.
    pub fn layout_faces_snapshot(&self) -> Vec<FontFace<'static>> {
        let mut identities = std::collections::HashSet::new();
        self.layout_faces(self.shape_of(self.chosen(self.role)))
            .into_iter()
            .chain(
                SHAPED
                    .iter()
                    .filter_map(|slot| slot.get()?.as_ref().cloned()),
            )
            .chain(fonts::fallbacks())
            .filter(|face| identities.insert(face.id))
            .collect()
    }

    /// Snapshots configured and already-parsed theme faces as `OwnedFace`s
    /// (including any active verified theme bundle font), so background
    /// shaping/rasterization workers resolve glyphs without touching TLS.
    pub fn owned_layout_faces_snapshot(&self) -> Vec<OwnedFace> {
        let mut identities = std::collections::HashSet::new();
        let mut faces = Vec::new();
        if let Some(bundled) = self.bundled_face(Some(self.role)) {
            if identities.insert(bundled.id()) {
                faces.push(bundled);
            }
        }
        for face in self.layout_faces_snapshot() {
            if identities.insert(face.id) {
                faces.push(OwnedFace::from_static_face(&face));
            }
        }
        faces
    }

    /// Resolves `id` to an `OwnedFace`, covering bundled theme fonts as well as
    /// compiled-in faces and shared fallbacks.
    pub fn owned_layout_face(&self, id: FaceId) -> Option<OwnedFace> {
        if !seeddesk_ui::appearance::TrustedSurface::active() {
            if let Some(bundled) = seeddesk_ui::appearance::theme::cached_bundle_face_by_id(id) {
                return Some(bundled);
            }
        }
        self.layout_face(id)
            .map(|face| OwnedFace::from_static_face(&face))
    }

    /// Exact indexed face coverage at a device-pixel size. Geometry remains
    /// with the immutable layout; the returned mask shares this Text's cache.
    pub fn layout_glyph_mask(
        &self,
        glyph: &PositionedGlyph,
        size_device: f32,
    ) -> Option<Arc<Glyph>> {
        if !size_device.is_finite() || size_device <= 0.0 {
            return None;
        }
        self.positioned_mask(glyph, size_device, None, 1)
    }
    /// Exact indexed coverage at a logical size and explicit destination scale.
    /// Role is raster cache context, not a request to reshape or change a face.
    pub fn glyph_mask(
        &self,
        glyph: &PositionedGlyph,
        size: f32,
        role: Option<FaceRole>,
        scale: i32,
    ) -> Option<Arc<Glyph>> {
        let scale = scale.max(1);
        let device = size * scale as f32;
        if !device.is_finite() || device <= 0.0 {
            return None;
        }
        self.positioned_mask(glyph, device, role, scale)
    }
    /// Retain this analysis with the source snapshot and reuse it for wrapped
    /// rows. Direction changes require a new analysis; size/theme/language do
    /// not. Each resulting row keeps original paragraph byte offsets.
    pub fn layout_paragraph(
        &self,
        source: Arc<str>,
        direction: Direction,
    ) -> Arc<text_layout::Paragraph> {
        Arc::new(text_layout::Paragraph::new(source, direction))
    }
    pub fn layout_paragraph_line(
        &self,
        paragraph: &text_layout::Paragraph,
        range: std::ops::Range<usize>,
        size: f32,
        language: Option<&str>,
    ) -> Option<Arc<LineLayout>> {
        self.paragraph_line_as(Some(self.role), paragraph, range, size, language)
    }
    pub fn content_paragraph_line(
        &self,
        paragraph: &text_layout::Paragraph,
        range: std::ops::Range<usize>,
        size: f32,
        language: Option<&str>,
    ) -> Option<Arc<LineLayout>> {
        self.paragraph_line_as(None, paragraph, range, size, language)
    }
    fn paragraph_line_as(
        &self,
        role: Option<FaceRole>,
        paragraph: &text_layout::Paragraph,
        range: std::ops::Range<usize>,
        size: f32,
        language: Option<&str>,
    ) -> Option<Arc<LineLayout>> {
        let scale = if role.is_some() { self.scale.get() } else { 1 };
        let pixels = layout_pixels(size, scale);
        let language = text_layout::Language {
            declared: language,
            preferred_han: preferred_han(),
        };
        let mut line = self.with_layout_faces(role, |faces| {
            paragraph.shape_range(range, faces, pixels, language)
        })?;
        if self.fallback.is_some() && pixels > 0.0 {
            self.apply_scalar_fallback(&mut line, paragraph.text(), pixels, role, scale);
        }
        Some(Arc::new(line))
    }
    fn layout_faces(&self, primary: &FontFace<'static>) -> Vec<FontFace<'static>> {
        let mut faces = vec![primary.clone()];
        if primary.id != self.own_shape.id {
            faces.push(self.own_shape.clone());
        }
        if let Some(original) = &self.original_shape {
            if !faces.iter().any(|f| f.id == original.id) {
                faces.push(original.clone());
            }
        }
        faces.extend(self.extra_faces.iter().cloned());
        if self.fallback.is_none() {
            faces.extend(fonts::fallbacks());
        }
        faces
    }
    fn layout_as<'l>(
        &self,
        role: Option<FaceRole>,
        text: &str,
        size: f32,
        direction: Direction,
        language: impl Into<text_layout::Language<'l>>,
        retain: bool,
    ) -> Arc<LineLayout> {
        let language = language.into();
        // Text whose own characters set no direction, such as a number,
        // stands the way the interface around it is laid out.
        let direction = match direction {
            Direction::Auto
                if seeddesk_locale::presentation::layout_direction().is_right_to_left() =>
            {
                text_layout::paragraph_direction_or(text, Direction::RightToLeft)
            }
            direction => direction,
        };
        let bundled = self.bundled_face(role).is_some();
        let primary_id = self.with_primary_face(role, |face| face.id);
        let fallback_face = role.map(|r| self.chosen(r));
        let scale = if role.is_some() { self.scale.get() } else { 1 };
        let pixels = layout_pixels(size, scale);
        let han = match language.preferred_han {
            Some(han) => Some(han),
            None => preferred_han(),
        };
        let lookup = LayoutLookup {
            bundled,
            face: primary_id,
            fallback_face,
            size: pixels.to_bits(),
            role: role.map_or(u8::MAX, |r| r as u8),
            scale,
            direction: direction as u8,
            language: language.declared,
            preferred_han: han,
            text,
        };
        if retain {
            if let Some(line) = self.layouts.borrow_mut().get(&lookup) {
                return line;
            }
        }
        let language = text_layout::Language {
            declared: language.declared,
            preferred_han: han,
        };
        let mut line = self.with_layout_faces(role, |faces| {
            text_layout::shape_line(text, faces, pixels, direction, language)
        });
        if self.fallback.is_some() && pixels > 0.0 {
            self.apply_scalar_fallback(&mut line, text, pixels, role, scale);
        }
        let line = Arc::new(line);
        self.layouts.borrow_mut().builds += 1;
        if !retain {
            return line;
        }
        let bytes = std::mem::size_of::<Option<LayoutEntry>>()
            + std::mem::size_of::<LineLayout>()
            + lookup.language.map_or(0, str::len)
            + lookup.preferred_han.map_or(0, str::len)
            + text.len()
            + line.glyphs.capacity() * std::mem::size_of::<PositionedGlyph>()
            + line.clusters.capacity() * std::mem::size_of::<text_layout::Cluster>()
            + line.carets.capacity() * std::mem::size_of::<text_layout::CaretStop>();
        self.layouts
            .borrow_mut()
            .insert(lookup, line.clone(), bytes);
        line
    }
    fn retain_glyph(&self, key: GlyphKey, glyph: Glyph) -> Arc<Glyph> {
        let glyph = Arc::new(glyph);
        let bytes = glyph.mask.len() + glyph.color.as_ref().map_or(0, Vec::len);
        if bytes <= text_layout::raster::MAX_MASK_BYTES {
            let mut cache = self.glyphs.borrow_mut();
            if cache.len() >= MAX_CACHED_GLYPHS
                || self.mask_bytes.get() + bytes > MAX_CACHED_MASK_BYTES
            {
                cache.clear();
                self.mask_bytes.set(0);
            }
            self.mask_bytes.set(self.mask_bytes.get() + bytes);
            cache.insert(key, glyph.clone());
        }
        glyph
    }
    fn legacy_glyph(
        &self,
        character: char,
        size: f32,
        role: Option<FaceRole>,
        scale: i32,
    ) -> Option<Arc<Glyph>> {
        let key = GlyphKey {
            bundled: false,
            face: FaceId(LEGACY_BASE | character as u64),
            glyph: 0,
            size: quantized(size).to_bits(),
            role: role.map_or(u8::MAX, |r| r as u8),
            scale,
        };
        if let Some(g) = self.glyphs.borrow().get(&key) {
            return Some(g.clone());
        }
        let glyph = self
            .fallback
            .as_ref()?
            .glyph(character, f32::from_bits(key.size))?;
        if !valid_legacy_glyph(&glyph) {
            return None;
        }
        Some(self.retain_glyph(key, glyph))
    }
    fn apply_scalar_fallback(
        &self,
        line: &mut LineLayout,
        text: &str,
        size: f32,
        role: Option<FaceRole>,
        scale: i32,
    ) {
        apply_scalar_fallback(line, text, |ch| {
            self.legacy_glyph(ch, size * scale as f32, role, scale)
                .map(|mask| mask.advance / scale as f32)
        });
    }
    fn positioned_mask(
        &self,
        g: &PositionedGlyph,
        size: f32,
        role: Option<FaceRole>,
        scale: i32,
    ) -> Option<Arc<Glyph>> {
        if !size.is_finite() || size <= 0.0 || size > text_layout::raster::MAX_RASTER_SIZE {
            return None;
        }
        let size = quantized(size);
        if g.face.0 & LEGACY_BASE == LEGACY_BASE {
            return self.legacy_glyph(char::from_u32(g.face.0 as u32)?, size, role, scale);
        }
        let bundled = if seeddesk_ui::appearance::TrustedSurface::active() {
            None
        } else {
            self.bundled_face(role)
                .filter(|face| face.id() == g.face)
                .or_else(|| seeddesk_ui::appearance::theme::cached_bundle_face_by_id(g.face))
        };
        let key = GlyphKey {
            bundled: bundled.is_some(),
            face: g.face,
            glyph: g.glyph,
            size: size.to_bits(),
            role: role.map_or(u8::MAX, |r| r as u8),
            scale,
        };
        if let Some(glyph) = self.glyphs.borrow().get(&key) {
            return Some(glyph.clone());
        }
        let m = match bundled {
            Some(bundled) => text_layout::raster::rasterize(&bundled.face()?, g.glyph, size)?,
            None => {
                let chosen = role.map(|r| self.shape_of(self.chosen(r)));
                let face = chosen
                    .into_iter()
                    .chain(std::iter::once(self.own_shape))
                    .chain(self.original_shape.iter())
                    .chain(self.extra_faces.iter())
                    .find(|f| f.id == g.face)
                    // Old immutable layouts still name their actual face after a
                    // theme change. Consult only already parsed theme identities here.
                    .or_else(|| {
                        [&OWN_SHAPE_SANS, &OWN_SHAPE_MONO]
                            .into_iter()
                            .chain(SHAPED.iter())
                            .find_map(|slot| slot.get()?.as_ref().filter(|f| f.id == g.face))
                    })
                    .or_else(|| fonts::face(g.face))?;
                text_layout::raster::rasterize(face, g.glyph, size)?
            }
        };
        let glyph = Glyph {
            mask: m.mask,
            width: m.width,
            height: m.height,
            left: m.left,
            top: m.top,
            advance: m.advance,
            color: m.color,
        };
        Some(self.retain_glyph(key, glyph))
    }

    /// How wide a string is, in whole logical pixels rounded up.
    pub fn measure(&self, text: &str, size: f32) -> i32 {
        self.measure_as(Some(self.role), None.into(), text, size)
    }

    fn measure_as(
        &self,
        role: Option<FaceRole>,
        language: text_layout::Language<'_>,
        text: &str,
        size: f32,
    ) -> i32 {
        round_up(
            self.layout_as(role, text, size, Direction::Auto, language, true)
                .width,
        )
    }
    /// Where the shared grapheme-safe caret sits for a source byte. An index
    /// inside a grapheme counts that complete grapheme, as the scalar API did.
    pub fn caret_offset(&self, text: &str, size: f32, index: usize) -> i32 {
        let byte = text_layout::ceil_grapheme_boundary(text, index);
        round(
            self.layout_line(text, size)
                .caret_x(Caret {
                    byte,
                    affinity: Affinity::Leading,
                })
                .unwrap_or_default(),
        )
    }
    pub fn index_at_offset(&self, text: &str, size: f32, offset: i32) -> usize {
        self.layout_line(text, size).hit_test(offset as f32).byte
    }

    /// Shortens `text` with an ellipsis to fit `available` logical pixels, returning `""` if even
    /// one character plus ellipsis will not fit.
    pub fn ellipsize(&self, text: &str, size: f32, available: i32) -> String {
        self.ellipsize_as(Some(self.role), None.into(), text, size, available)
    }

    fn ellipsize_as(
        &self,
        role: Option<FaceRole>,
        language: text_layout::Language<'_>,
        text: &str,
        size: f32,
        available: i32,
    ) -> String {
        self.fit_ellipsis((role, language), text, size, available, false)
    }
    pub fn ellipsize_start(&self, text: &str, size: f32, available: i32) -> String {
        self.fit_ellipsis((Some(self.role), None.into()), text, size, available, true)
    }

    /// Truncates `text` with an ellipsis before `text[end..]` (e.g. preserving file extensions);
    /// falls back to `ellipsize_start` if even ellipsis + suffix exceed `available`.
    /// Out-of-bounds or non-char-boundary `end` falls back to normal truncation.
    pub fn ellipsize_keeping_end(
        &self,
        text: &str,
        end: usize,
        size: f32,
        available: i32,
    ) -> String {
        if available <= 0 {
            return String::new();
        }
        if self.measure(text, size) <= available {
            return text.to_owned();
        }
        let Some(kept) = text.get(end..).filter(|kept| !kept.is_empty() && end > 0) else {
            return self.ellipsize(text, size, available);
        };
        let shortened = self.ellipsize(&text[..end], size, available - self.measure(kept, size));
        if shortened.is_empty() {
            return self.ellipsize_start(text, size, available);
        }
        let fitted = format!("{shortened}{kept}");
        if self.measure(&fitted, size) <= available {
            fitted
        } else {
            self.ellipsize_start(text, size, available)
        }
    }
    fn fit_ellipsis(
        &self,
        (role, language): (Option<FaceRole>, text_layout::Language<'_>),
        text: &str,
        size: f32,
        available: i32,
        keep_end: bool,
    ) -> String {
        if available <= 0 {
            return String::new();
        }
        if self.measure_as(role, language, text, size) <= available {
            return text.to_owned();
        }
        let bounds = text_layout::grapheme_boundaries(text);
        let count = bounds.len() - 1;
        let mut fit = String::new();
        // Each candidate is shaped together with its ellipsis, so kerning and
        // joining cannot make the returned result exceed the available room.
        // Search bounds the number of layouts for a very long label.
        let (mut lo, mut hi) = (1, count);
        while lo < hi {
            let kept = lo + (hi - lo) / 2;
            let candidate = if keep_end {
                format!("{ELLIPSIS}{}", &text[bounds[count - kept]..])
            } else {
                format!("{}{ELLIPSIS}", &text[..bounds[kept]])
            };
            if self.measure_as(role, language, &candidate, size) <= available {
                fit = candidate;
                lo = kept + 1;
            } else {
                hi = kept;
            }
        }
        fit
    }

    pub fn draw(
        &self,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        text: &str,
        size: f32,
        colour: u32,
    ) -> i32 {
        self.draw_ink(
            canvas,
            f64::from(x),
            f64::from(baseline),
            text,
            size,
            Ink::solid(colour),
        )
    }

    /// Draws one line in `ink` at fractional `f64` logical coordinates (for panned/zoomed canvases
    /// off the integer grid); returns pen advance.
    pub fn draw_ink(
        &self,
        canvas: &mut Canvas,
        x: f64,
        baseline: f64,
        text: &str,
        size: f32,
        ink: Ink,
    ) -> i32 {
        self.draw_ink_as(
            Some(self.role),
            canvas,
            (x, baseline),
            (text, None, None.into()),
            size,
            ink,
            false,
        )
    }

    /// Lay one line down and record it as shown ([`crate::shown_text`]),
    /// with its selection, if any, behind it. `whole` is the complete value
    /// of a line shown shortened; `language` is the one the text declares.
    #[allow(clippy::too_many_arguments)]
    fn draw_ink_as(
        &self,
        role: Option<FaceRole>,
        canvas: &mut Canvas,
        (x, baseline): (f64, f64),
        (text, whole, language): (&str, Option<&str>, text_layout::Language<'_>),
        size: f32,
        ink: Ink,
        bold: bool,
    ) -> i32 {
        if role.is_some() {
            self.set_scale(canvas.scale());
        }
        let line = self.layout_as(role, text, size, Direction::Auto, language, true);
        if role.is_some() && !canvas.is_content() {
            let highlight = crate::shown_text::record(
                (x, baseline),
                canvas.scale(),
                canvas.view(),
                &line,
                text,
                whole,
            );
            if !highlight.is_empty() {
                canvas.inked(seeddesk_ui::appearance::Ink::Fill, |canvas| {
                    for area in highlight {
                        canvas.fill_device(area, crate::theme::field_selection());
                    }
                });
            }
        }
        self.draw_layout_as(role, canvas, (x, baseline), &line, size, ink, bold)
    }
    /// Paint retained immutable geometry, including paragraph rows, without
    /// reshaping source. Origin and size are logical pixels; masks follow the
    /// destination canvas scale and the exact face named by each glyph.
    pub fn draw_layout(
        &self,
        canvas: &mut Canvas,
        origin: (f64, f64),
        line: &LineLayout,
        size: f32,
        ink: Ink,
    ) -> i32 {
        self.draw_layout_as(Some(self.role), canvas, origin, line, size, ink, false)
    }
    #[allow(clippy::too_many_arguments)]
    fn draw_layout_as(
        &self,
        role: Option<FaceRole>,
        canvas: &mut Canvas,
        (x, baseline): (f64, f64),
        line: &LineLayout,
        size: f32,
        ink: Ink,
        bold: bool,
    ) -> i32 {
        self.stamp_glyphs(
            role,
            canvas,
            (x, baseline),
            line.glyphs.iter(),
            size,
            ink,
            bold,
        );
        round(line.width)
    }
    /// Paints only the glyph indices in `glyphs` in paint order at `draw_layout` positions (for
    /// `HorizontalIndex` culling).
    /// Out-of-bounds indices are ignored.
    pub fn draw_layout_glyphs(
        &self,
        canvas: &mut Canvas,
        origin: (f64, f64),
        line: &LineLayout,
        glyphs: &[usize],
        size: f32,
        ink: Ink,
    ) {
        self.stamp_glyphs(
            Some(self.role),
            canvas,
            origin,
            glyphs.iter().filter_map(|at| line.glyphs.get(*at)),
            size,
            ink,
            false,
        );
    }
    #[allow(clippy::too_many_arguments)]
    fn stamp_glyphs<'a>(
        &self,
        role: Option<FaceRole>,
        canvas: &mut Canvas,
        (x, baseline): (f64, f64),
        glyphs: impl Iterator<Item = &'a PositionedGlyph>,
        size: f32,
        ink: Ink,
        bold: bool,
    ) {
        let scale = canvas.scale();
        if role.is_some() {
            self.set_scale(scale);
        }
        let device_size = size * scale as f32;
        let smear = if bold {
            (device_size * BOLD_SMEAR).ceil().max(1.0) as usize
        } else {
            0
        };
        let origin_x = round(x as f32 * scale as f32);
        let origin_y = round(baseline as f32 * scale as f32);
        for g in glyphs {
            if let Some(mask) = self.positioned_mask(g, device_size, role, scale) {
                if mask.width > 0 && mask.height > 0 && ink.alpha > 0.0 {
                    let x = origin_x + round(g.x * scale as f32) + mask.left;
                    let y = origin_y + round(g.y * scale as f32) + mask.top;
                    if let Some(color) = &mask.color {
                        canvas.stamp_color(x, y, mask.width, color, ink.alpha);
                    } else if smear > 0 {
                        let Ok(w) = usize::try_from(mask.width) else {
                            continue;
                        };
                        let Ok(h) = usize::try_from(mask.height) else {
                            continue;
                        };
                        let widened = embolden_mask(&mask.mask, w, h, smear);
                        if let Ok(widened_width) = i32::try_from(w + smear) {
                            canvas.stamp_faded(
                                x,
                                y,
                                widened_width,
                                &widened,
                                ink.colour,
                                ink.alpha,
                            );
                        }
                    } else {
                        canvas.stamp_faded(x, y, mask.width, &mask.mask, ink.colour, ink.alpha);
                    }
                }
            }
        }
    }

    /// Width of content text in destination pixels, using `self`'s own face at exact `size`
    /// regardless of theme or screen scale so exported media renders identically everywhere.
    pub fn content_width(&self, text: &str, size: f32) -> i32 {
        round_up(
            self.layout_as(None, text, size, Direction::Auto, None, true)
                .width,
        )
    }

    /// How tall one line of content text is, top to bottom, in the
    /// destination's own pixels.
    pub fn content_line_height(&self, size: f32) -> i32 {
        let size = quantized(size);
        let (ascent, descent) = self
            .own_shape
            .line_metrics(size)
            .map_or((size * 0.8, -size * 0.2), |line| {
                (line.ascent, line.descent)
            });
        round_up(ascent - descent)
    }

    /// `lay` must not call back into `self` (re-entrancy risk); color glyphs are laid as alpha
    /// silhouettes.
    pub fn lay_content(
        &self,
        x: i32,
        baseline: i32,
        text: &str,
        size: f32,
        lay: impl FnMut(i32, i32, u8),
    ) {
        self.lay_content_cancellable(x, baseline, text, size, &|| false, lay);
    }

    /// Visit content coverage, stopping before a glyph or glyph row when
    /// cancellation is requested. Returns false for an incomplete visit.
    pub fn lay_content_cancellable(
        &self,
        x: i32,
        baseline: i32,
        text: &str,
        size: f32,
        cancelled: &dyn Fn() -> bool,
        mut lay: impl FnMut(i32, i32, u8),
    ) -> bool {
        let line = self.layout_as(None, text, size, Direction::Auto, None, true);
        for g in &line.glyphs {
            if cancelled() {
                return false;
            }
            let Some(mask) = self.positioned_mask(g, size, None, 1) else {
                continue;
            };
            let left = x + round(g.x) + mask.left;
            let top = baseline + round(g.y) + mask.top;
            if let Ok(stride) = usize::try_from(mask.width) {
                for (index, coverage) in mask.mask.iter().enumerate() {
                    if stride > 0 && index % stride == 0 && cancelled() {
                        return false;
                    }
                    if *coverage == 0 || stride == 0 {
                        continue;
                    }
                    let (Ok(row), Ok(column)) =
                        (i32::try_from(index / stride), i32::try_from(index % stride))
                    else {
                        break;
                    };
                    lay(left + column, top + row, *coverage);
                }
            }
        }
        true
    }

    /// Draws `text` vertically centred and `align`-positioned inside `area` (ellipsizing if
    /// needed), returning the box the drawn text actually occupies (used by inspection highlights).
    pub fn draw_in(
        &self,
        canvas: &mut Canvas,
        area: Rect,
        align: Align,
        text: &str,
        size: f32,
        colour: u32,
    ) -> Rect {
        self.draw_in_ink(canvas, area, align, text, size, Ink::solid(colour))
    }

    /// [`Text::draw_in`] for a line whose end, `text[end..]`, stays whole
    /// when it is shortened ([`Text::ellipsize_keeping_end`]): a file name
    /// keeps its suffix.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_in_keeping_end(
        &self,
        canvas: &mut Canvas,
        area: Rect,
        align: Align,
        text: &str,
        end: Option<usize>,
        size: f32,
        colour: u32,
    ) -> Rect {
        self.set_scale(canvas.scale());
        let fitted = end.map_or_else(
            || text.to_owned(),
            |end| self.ellipsize_keeping_end(text, end, size, area.width),
        );
        self.draw_fitted(
            Some(self.role),
            canvas,
            (area, align),
            (&fitted, text, None.into()),
            size,
            Ink::solid(colour),
            false,
        )
    }

    /// [`Text::draw_in_keeping_end`] with parts of the line lit up, such as the words a search
    /// found in it. Copying still copies the whole line.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_in_keeping_end_marked(
        &self,
        canvas: &mut Canvas,
        area: Rect,
        align: Align,
        text: &str,
        end: Option<usize>,
        size: f32,
        colour: u32,
        marks: &Marks<'_>,
    ) -> Rect {
        self.set_scale(canvas.scale());
        // Shortened here as below, so the marks stand under the letters that are drawn.
        let fitted = match end {
            Some(end) => self.ellipsize_keeping_end(text, end, size, area.width),
            None => self.ellipsize(text, size, area.width),
        };
        let width = self.measure(&fitted, size);
        let x = match align.physical() {
            Align::Left | Align::Start => area.x,
            Align::Centre => area.x + (area.width - width) / 2,
            Align::Right | Align::End => area.right() - width,
        };
        let height = self.line_height(size).min(area.height);
        let line = self.layout_line(&fitted, size);
        let lit: Vec<Rect> = marks
            .ranges
            .iter()
            .flat_map(|range| in_fitted(text, &fitted, range))
            .flat_map(|range| line.selection_rectangles(range))
            .map(|part| {
                let left = x + part.x.floor() as i32;
                let right = x + (part.x + part.width).ceil() as i32;
                Rect::new(
                    left,
                    area.y + (area.height - height) / 2,
                    right - left,
                    height,
                )
                .intersect(area)
            })
            .filter(|part| !part.is_empty())
            .collect();
        for part in &lit {
            canvas.fill(*part, marks.fill);
        }
        let drawn = self.draw_in_keeping_end(canvas, area, align, text, end, size, colour);
        if marks.ink != colour {
            let _again = crate::shown_text::unrecorded();
            for part in &lit {
                canvas.clipped(*part, |canvas| {
                    canvas.fill(*part, marks.fill);
                    self.draw_in_keeping_end(canvas, area, align, text, end, size, marks.ink);
                });
            }
        }
        drawn
    }

    /// [`Text::draw_in`] for a line whose end says the most, a path for one:
    /// when it is shortened, its start gives way
    /// ([`Text::ellipsize_start`]). Copying it still copies the whole.
    pub fn draw_in_from_the_end(
        &self,
        canvas: &mut Canvas,
        area: Rect,
        align: Align,
        text: &str,
        size: f32,
        colour: u32,
    ) -> Rect {
        self.set_scale(canvas.scale());
        let fitted = self.ellipsize_start(text, size, area.width);
        self.draw_fitted(
            Some(self.role),
            canvas,
            (area, align),
            (&fitted, text, None.into()),
            size,
            Ink::solid(colour),
            false,
        )
    }

    /// Like [`Text::draw_in`] for document/artwork content: uses this text's own fixed face
    /// instead of the UI theme face and skips window `shown_text` recording.
    pub fn draw_content_in(
        &self,
        canvas: &mut Canvas,
        area: Rect,
        align: Align,
        text: &str,
        size: f32,
        colour: u32,
    ) -> Rect {
        self.draw_in_ink_as(
            None,
            canvas,
            (area, align),
            (text, None.into()),
            size,
            Ink::solid(colour),
            false,
        )
    }
    pub fn draw_in_ink(
        &self,
        canvas: &mut Canvas,
        area: Rect,
        align: Align,
        text: &str,
        size: f32,
        ink: Ink,
    ) -> Rect {
        self.draw_in_ink_as(
            Some(self.role),
            canvas,
            (area, align),
            (text, None.into()),
            size,
            ink,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_in_ink_as(
        &self,
        role: Option<FaceRole>,
        canvas: &mut Canvas,
        (area, align): (Rect, Align),
        (text, language): (&str, text_layout::Language<'_>),
        size: f32,
        ink: Ink,
        bold: bool,
    ) -> Rect {
        if area.is_empty() {
            return Rect::EMPTY;
        }
        // The canvas says how many buffer pixels make a logical one, and the
        // shortening and measuring below have to walk at that same scale as
        // the drawing they decide for.
        if role.is_some() {
            self.set_scale(canvas.scale());
        }
        let shortened = self.ellipsize_as(role, language, text, size, area.width);
        self.draw_fitted(
            role,
            canvas,
            (area, align),
            (&shortened, text, language),
            size,
            ink,
            bold,
        )
    }

    /// Draw `fitted`, the part of `whole` that `area` has room for, so that
    /// copying it copies the whole.
    #[allow(clippy::too_many_arguments)]
    fn draw_fitted(
        &self,
        role: Option<FaceRole>,
        canvas: &mut Canvas,
        (area, align): (Rect, Align),
        (fitted, whole, language): (&str, &str, text_layout::Language<'_>),
        size: f32,
        ink: Ink,
        bold: bool,
    ) -> Rect {
        if area.is_empty() {
            return Rect::EMPTY;
        }
        let width = self.measure_as(role, language, fitted, size);
        let x = match align.physical() {
            Align::Left | Align::Start => area.x,
            Align::Centre => area.x + (area.width - width) / 2,
            Align::Right | Align::End => area.right() - width,
        };
        let baseline = self.centred_baseline_as(role, area, size);
        canvas.clipped(area, |canvas| {
            self.draw_ink_as(
                role,
                canvas,
                (f64::from(x), f64::from(baseline)),
                (fitted, Some(whole), language),
                size,
                ink,
                bold,
            );
        });
        let height = self.line_height_as(role, size).min(area.height);
        Rect::new(x, area.y + (area.height - height) / 2, width, height)
    }
}

/// Parts of a line to light up, as bytes of the whole line: the fill behind them, and the colour
/// of the letters that stands out from it.
#[derive(Clone, Copy, Debug)]
pub struct Marks<'a> {
    pub ranges: &'a [std::ops::Range<usize>],
    pub fill: u32,
    pub ink: u32,
}

/// Where `range` of `whole` is in `fitted`, which is `whole` with an ellipsis for one part of it:
/// a range over that part stands on both sides of the ellipsis, or nowhere.
fn in_fitted(
    whole: &str,
    fitted: &str,
    range: &std::ops::Range<usize>,
) -> Vec<std::ops::Range<usize>> {
    if fitted == whole {
        return vec![range.clone()];
    }
    let Some((before, after)) = fitted.split_once(ELLIPSIS) else {
        return Vec::new();
    };
    if !whole.starts_with(before) || !whole.ends_with(after) {
        return Vec::new();
    }
    let resumes = whole.len() - after.len();
    let behind = before.len() + ELLIPSIS.len_utf8();
    [
        range.start..range.end.min(before.len()),
        (range.start.max(resumes) - resumes + behind)..(range.end.max(resumes) - resumes + behind),
    ]
    .into_iter()
    .filter(|part| part.start < part.end)
    .collect()
}

/// Borrowed view of `Text` using an alternate theme role (`heading`/`display`, falling back to
/// body), optional declared BCP 47 language, or synthesized bold while sharing the parent's cache
/// and scale.
#[derive(Clone, Copy)]
pub struct Voice<'a> {
    text: &'a Text,
    role: FaceRole,
    language: text_layout::Language<'a>,
    bold: bool,
}

impl<'a> Voice<'a> {
    /// Draw this voice with synthesized bold weight without changing its
    /// horizontal advance.
    #[must_use]
    pub fn bold(self) -> Self {
        Self { bold: true, ..self }
    }
    /// This voice for text that declares its `language`, which then wins
    /// over what kana or Hangul imply and over the person's preferred forms
    /// for Chinese characters. None declares nothing.
    #[must_use]
    pub fn declared(self, language: Option<&'a str>) -> Self {
        Self {
            language: text_layout::Language {
                declared: language,
                ..self.language
            },
            ..self
        }
    }

    /// Keep a paragraph's inferred CJK forms while measuring and painting
    /// its wrapped words, even when a word itself contains only Han.
    pub fn with_han_language(self, language: Option<&'static str>) -> Self {
        Self {
            language: text_layout::Language {
                preferred_han: language,
                ..self.language
            },
            ..self
        }
    }

    pub fn measure(&self, text: &str, size: f32) -> i32 {
        self.text
            .measure_as(Some(self.role), self.language, text, size)
    }

    pub fn line_height(&self, size: f32) -> i32 {
        self.text.line_height_as(Some(self.role), size)
    }

    pub fn centred_baseline(&self, area: Rect, size: f32) -> i32 {
        self.text.centred_baseline_as(Some(self.role), area, size)
    }

    pub fn ellipsize(&self, text: &str, size: f32, available: i32) -> String {
        self.text
            .ellipsize_as(Some(self.role), self.language, text, size, available)
    }

    pub fn draw(
        &self,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        text: &str,
        size: f32,
        colour: u32,
    ) -> i32 {
        self.draw_ink(
            canvas,
            f64::from(x),
            f64::from(baseline),
            text,
            size,
            Ink::solid(colour),
        )
    }

    pub fn draw_ink(
        &self,
        canvas: &mut Canvas,
        x: f64,
        baseline: f64,
        text: &str,
        size: f32,
        ink: Ink,
    ) -> i32 {
        self.text.draw_ink_as(
            Some(self.role),
            canvas,
            (x, baseline),
            (text, None, self.language),
            size,
            ink,
            self.bold,
        )
    }

    pub fn draw_in(
        &self,
        canvas: &mut Canvas,
        area: Rect,
        align: Align,
        text: &str,
        size: f32,
        colour: u32,
    ) -> Rect {
        self.draw_in_ink(canvas, area, align, text, size, Ink::solid(colour))
    }

    pub fn draw_in_ink(
        &self,
        canvas: &mut Canvas,
        area: Rect,
        align: Align,
        text: &str,
        size: f32,
        ink: Ink,
    ) -> Rect {
        self.text.draw_in_ink_as(
            Some(self.role),
            canvas,
            (area, align),
            (text, self.language),
            size,
            ink,
            self.bold,
        )
    }
}

pub fn points(size: i32) -> f32 {
    seeddesk_ui::appearance::text_pixels(size as f32)
}

/// A passphrase as one bullet per extended grapheme, without revealing its
/// scalar count or persisting any derived text.
pub fn masked(text: &str) -> String {
    text_layout::grapheme_boundaries(text)
        .windows(2)
        .map(|_| BULLET)
        .collect()
}

fn quantized(size: f32) -> f32 {
    (size * 20.0).round().max(1.0) / 20.0
}

/// The logical size a line is shaped at: its device size quantized as glyph
/// masks are, so geometry and masks agree at every screen scale.
fn layout_pixels(size: f32, scale: i32) -> f32 {
    if size.is_finite() && size > 0.0 {
        quantized(size * scale as f32) / scale as f32
    } else {
        0.0
    }
}

/// The one placement routine for opaque scalar fallbacks, used by both
/// Text and detached workers with the same validated glyph advances.
fn apply_scalar_fallback(
    line: &mut LineLayout,
    text: &str,
    mut advance: impl FnMut(char) -> Option<f32>,
) {
    let mut shift = 0.0;
    let mut by_source: HashMap<usize, Vec<PositionedGlyph>> = HashMap::new();
    for g in std::mem::take(&mut line.glyphs) {
        by_source.entry(g.source.start).or_default().push(g);
    }
    for c in &mut line.clusters {
        let group = by_source.remove(&c.source.start).unwrap_or_default();
        let missing = group.iter().any(|g| g.glyph == 0 && g.source == c.source);
        if missing {
            let mut replacements = Vec::new();
            for ch in text[c.source.clone()].chars() {
                if let Some(advance) = advance(ch) {
                    replacements.push((ch, advance));
                }
            }
            if !replacements.is_empty() {
                let width = replacements.iter().map(|(_, a)| a).sum::<f32>();
                c.x += shift;
                let mut pen = c.x;
                for (ch, advance) in replacements {
                    line.glyphs.push(PositionedGlyph {
                        face: FaceId(LEGACY_BASE | ch as u64),
                        glyph: 0,
                        source: c.source.clone(),
                        x: pen,
                        y: 0.0,
                        advance,
                    });
                    pen += advance;
                }
                shift += width - c.width;
                c.width = width;
                continue;
            }
        }
        for mut g in group {
            g.x += shift;
            line.glyphs.push(g);
        }
        c.x += shift;
    }
    line.width += shift;
    line.rebuild_carets();
}

fn valid_legacy_glyph(glyph: &Glyph) -> bool {
    glyph.advance.is_finite()
        && glyph.advance >= 0.0
        && glyph.mask.len() <= text_layout::raster::MAX_MASK_BYTES
}

struct FallbackSnapshot {
    provider: Arc<dyn Fallback + Sync>,
    // Only metrics survive rasterization here, never source or mask bytes.
    // Each LineShaper clone has its own bounded cache at its fixed device
    // size, so excerpt painting never waits on a worker rasterizing a glyph.
    metrics: Mutex<HashMap<char, Option<text_layout::GlyphMetrics>>>,
}
impl Clone for FallbackSnapshot {
    fn clone(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            metrics: Mutex::new(HashMap::new()),
        }
    }
}
impl FallbackSnapshot {
    fn metrics(&self, ch: char, size: f32) -> Option<text_layout::GlyphMetrics> {
        let mut cache = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(metrics) = cache.get(&ch) {
            return *metrics;
        }
        let metrics = self
            .provider
            .glyph(ch, quantized(size))
            .filter(valid_legacy_glyph)
            .map(|glyph| text_layout::GlyphMetrics {
                left: glyph.left,
                top: glyph.top,
                width: glyph.width,
                height: glyph.height,
                advance: glyph.advance,
            });
        if cache.len() >= MAX_CACHED_GLYPHS {
            cache.clear();
        }
        cache.insert(ch, metrics);
        metrics
    }
}

#[derive(Clone)]
pub struct LineShaper {
    faces: Vec<OwnedFace>,
    pixels: f32,
    raster_scale: i32,
    output_scale: f64,
    fallback: Option<Box<FallbackSnapshot>>,
    preferred_han: Option<&'static str>,
}
impl std::fmt::Debug for LineShaper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LineShaper")
            .field(
                "faces",
                &self.faces.iter().map(OwnedFace::id).collect::<Vec<_>>(),
            )
            .field("pixels", &self.pixels)
            .field("raster_scale", &self.raster_scale)
            .field("output_scale", &self.output_scale)
            .field("fallback", &self.fallback.is_some())
            .field("preferred_han", &self.preferred_han)
            .finish()
    }
}
impl LineShaper {
    pub fn shape(&self, text: &str) -> LineLayout {
        self.shape_with_direction(text, Direction::Auto)
    }
    fn shape_with_direction(&self, text: &str, direction: Direction) -> LineLayout {
        self.shape_with_width_direction(text, direction).0
    }
    pub fn shape_with_width(&self, text: &str) -> (LineLayout, i32) {
        self.shape_with_width_direction(text, Direction::Auto)
    }
    fn shape_with_width_direction(&self, text: &str, direction: Direction) -> (LineLayout, i32) {
        let language = text_layout::Language {
            declared: None,
            preferred_han: self.preferred_han,
        };
        let borrowed: Vec<FontFace<'_>> = self.faces.iter().filter_map(OwnedFace::face).collect();
        let mut line = text_layout::shape_line(text, &borrowed, self.pixels, direction, language);
        if let Some(fallback) = self.fallback.as_ref().filter(|_| self.pixels > 0.0) {
            apply_scalar_fallback(&mut line, text, |ch| {
                fallback
                    .metrics(ch, self.pixels * self.raster_scale as f32)
                    .map(|m| m.advance / self.raster_scale as f32)
            });
        }
        // Round native width up before applying `output_scale` to match `Text::content_width`.
        let measured_width = (f64::from(round_up(line.width)) * self.output_scale).round() as i32;
        if self.output_scale != 1.0 {
            let scale = |value: f32| (f64::from(value) * self.output_scale) as f32;
            for glyph in &mut line.glyphs {
                glyph.x = scale(glyph.x);
                glyph.y = scale(glyph.y);
                glyph.advance = scale(glyph.advance);
            }
            for cluster in &mut line.clusters {
                cluster.x = scale(cluster.x);
                cluster.width = scale(cluster.width);
            }
            for stop in &mut line.carets {
                stop.x = scale(stop.x);
            }
            line.width = scale(line.width);
            line.ascent = scale(line.ascent);
            line.descent = scale(line.descent);
        }
        (line, measured_width)
    }
    /// Applies a uniform post-shaping scale without altering glyph choice, quantized font size,
    /// clusters, or affinity.
    /// Hosts must include this transform in `Metrics::layout_key`.
    pub fn scaled(mut self, scale: f64) -> Option<Self> {
        let scale = self.output_scale * scale;
        if !scale.is_finite() || !(scale as f32).is_finite() || scale as f32 <= 0.0 {
            return None;
        }
        self.output_scale = scale;
        Some(self)
    }
    /// Provisional display-only shape of `text[range]` in `text`'s paragraph direction with
    /// absolute offsets while the full line shapes elsewhere.
    /// Caller must keep `range` short and on grapheme boundaries; never use for input.
    pub fn shape_excerpt(&self, text: &str, range: std::ops::Range<usize>) -> LineLayout {
        let mut line =
            self.shape_with_direction(&text[range.clone()], text_layout::paragraph_direction(text));
        line.offset_source(range.start, text.len());
        line
    }
    pub const fn pixels(&self) -> f32 {
        (self.pixels as f64 * self.output_scale) as f32
    }
    pub fn glyph_metrics(&self, face: FaceId, glyph: u16) -> Option<text_layout::GlyphMetrics> {
        let (metrics, scale) = if face.0 & LEGACY_BASE == LEGACY_BASE {
            (
                self.fallback.as_ref()?.metrics(
                    char::from_u32(face.0 as u32)?,
                    self.pixels * self.raster_scale as f32,
                )?,
                self.output_scale / f64::from(self.raster_scale),
            )
        } else {
            (
                self.faces
                    .iter()
                    .find(|f| f.id() == face)?
                    .glyph_metrics(glyph, self.pixels)?,
                self.output_scale,
            )
        };
        if scale == 1.0 {
            return Some(metrics);
        }
        let left = (f64::from(metrics.left) * scale).floor() as i32;
        let top = (f64::from(metrics.top) * scale).floor() as i32;
        Some(text_layout::GlyphMetrics {
            left,
            top,
            width: (((f64::from(metrics.left) + f64::from(metrics.width)) * scale).ceil() as i32)
                .saturating_sub(left),
            height: (((f64::from(metrics.top) + f64::from(metrics.height)) * scale).ceil() as i32)
                .saturating_sub(top),
            advance: (f64::from(metrics.advance) * scale) as f32,
        })
    }
}

fn round(value: f32) -> i32 {
    let rounded = f64::from(value).round().clamp(-1.0e9, 1.0e9);
    rounded as i32
}

pub fn round_up(value: f32) -> i32 {
    let rounded = f64::from(value).ceil().clamp(-1.0e9, 1.0e9);
    rounded as i32
}

fn f64_from(value: i32) -> f64 {
    f64::from(value)
}

/// Break paragraphs using the same selected face and size as painting. Long
/// filenames split only at original grapheme boundaries and lose no content.
pub fn wrap(text: &Text, message: &str, width: i32, pixels: f32) -> Vec<String> {
    let rows: Vec<String> =
        wrapped_lines(text, message.chars(), width, pixels, WrapState::default()).collect();
    crate::shown_text::wrapped(message, &rows);
    rows
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WrapState {
    continuing: bool,
    finished: bool,
}
impl WrapState {
    pub const fn is_finished(self) -> bool {
        self.finished
    }
}

pub struct WrappedLines<'a, I> {
    text: &'a Text,
    input: I,
    width: i32,
    pixels: f32,
    state: WrapState,
    content: bool,
}

pub fn wrapped_lines<I: Iterator<Item = char> + Clone>(
    text: &Text,
    input: I,
    width: i32,
    pixels: f32,
    state: WrapState,
) -> WrappedLines<'_, I> {
    WrappedLines {
        text,
        input,
        width: width.max(1),
        pixels,
        state,
        content: false,
    }
}

/// Like [`wrapped_lines`], measuring in `text`'s fixed content face rather than
/// the active UI theme face.
pub fn wrapped_content_lines<I: Iterator<Item = char> + Clone>(
    text: &Text,
    input: I,
    width: i32,
    pixels: f32,
    state: WrapState,
) -> WrappedLines<'_, I> {
    WrappedLines {
        text,
        input,
        width: width.max(1),
        pixels,
        state,
        content: true,
    }
}
impl<I> WrappedLines<'_, I> {
    fn measure(&self, candidate: &str) -> i32 {
        if self.content {
            self.text.content_width(candidate, self.pixels)
        } else {
            self.text.measure(candidate, self.pixels)
        }
    }
}
impl<I: Clone> WrappedLines<'_, I> {
    pub fn checkpoint(&self) -> (I, WrapState) {
        (self.input.clone(), self.state)
    }
}
fn take_grapheme<I: Iterator<Item = char> + Clone>(input: &mut I) -> Option<String> {
    let mut cluster = input.next()?.to_string();
    let mut cursor = text_layout::IncrementalGrapheme::new();
    cursor.boundary(&cluster);
    while let Some(next) = input.clone().next() {
        cluster.push(next);
        if let Some(end) = cursor.boundary(&cluster) {
            cluster.truncate(end);
            break;
        }
        input.next();
    }
    Some(cluster)
}
impl<I: Iterator<Item = char> + Clone> Iterator for WrappedLines<'_, I> {
    type Item = String;
    fn next(&mut self) -> Option<String> {
        if self.state.finished {
            return None;
        }
        let mut probe = self.input.clone();
        let mut candidate = String::new();
        let mut bounds = vec![0];
        let (mut target, mut known_fit) = (1usize, 0usize);
        // A line break ends the row; `newline` counts its characters, so a
        // CRLF from a Windows-written file is taken whole and never drawn.
        let (mut ended, mut newline) = (false, 0);
        let fit = loop {
            while bounds.len() - 1 < target {
                match probe.clone().next() {
                    None => {
                        ended = true;
                        break;
                    }
                    Some('\n') => {
                        newline = 1;
                        break;
                    }
                    Some('\r') => {
                        newline = if probe.clone().nth(1) == Some('\n') {
                            2
                        } else {
                            1
                        };
                        break;
                    }
                    Some(_) => {
                        candidate.push_str(
                            &take_grapheme(&mut probe).expect("the probe has a grapheme"),
                        );
                        bounds.push(candidate.len());
                    }
                }
            }
            let count = bounds.len() - 1;
            if self.measure(&candidate) <= self.width {
                known_fit = count;
                if ended || newline > 0 {
                    break count;
                }
                target = target.saturating_mul(2);
            } else {
                let (mut lo, mut hi) = (known_fit, count);
                while lo + 1 < hi {
                    let mid = lo + (hi - lo) / 2;
                    if self.measure(&candidate[..bounds[mid]]) <= self.width {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                // A single oversized grapheme remains whole and makes forward
                // progress, as the old iterator did for an oversized scalar.
                break lo.max(1);
            }
        };
        let end = bounds[fit];
        let all = end == candidate.len()
            && (ended || newline > 0)
            && self.measure(&candidate) <= self.width;
        let space = (!all)
            .then(|| {
                bounds[..=fit]
                    .windows(2)
                    .filter(|r| r[0] > 0 && &candidate[r[0]..r[1]] == " ")
                    .map(|r| r[0])
                    .next_back()
            })
            .flatten();
        let (cut, consume) = space.map_or((end, end), |i| (i, i + 1));
        for _ in candidate[..consume].chars() {
            self.input.next();
        }
        if all {
            for _ in 0..newline {
                self.input.next();
            }
        }
        if all && ended {
            self.state.finished = true;
        }
        self.state.continuing = space.is_none() && !all;
        Some(candidate[..cut].to_owned())
    }
}

/// Wraps into at most `lines` rows; the last row joins all remaining text with spaces so
/// `Text::draw_in` can ellipsize it instead of silently dropping tail text.
pub fn wrap_lines(
    text: &Text,
    message: &str,
    width: i32,
    pixels: f32,
    lines: usize,
) -> Vec<String> {
    if lines == 0 {
        return Vec::new();
    }
    let mut wrapped = wrap(text, message, width, pixels);
    if wrapped.len() > lines {
        let rest = wrapped.split_off(lines - 1).join(" ");
        wrapped.push(rest);
        crate::shown_text::wrapped(message, &wrapped);
    }
    wrapped
}

#[cfg(test)]
mod tests {
    #[test]
    fn marks_stand_on_the_letters_a_shortened_line_still_shows() {
        let dots = super::ELLIPSIS;
        let whole = "harbour-repair-list.tar.gz";
        let fitted = format!("harbour-re{dots}.tar.gz");
        let shown = |range: std::ops::Range<usize>| -> Vec<&str> {
            super::in_fitted(whole, &fitted, &range)
                .into_iter()
                .map(|part| &fitted[part])
                .collect()
        };
        assert_eq!(shown(0..7), ["harbour"]);
        assert_eq!(shown(8..14), ["re"], "only what is still drawn");
        assert!(shown(15..19).is_empty(), "what gave way is not marked");
        assert_eq!(shown(20..26), ["tar.gz"]);
        assert_eq!(shown(0..26), ["harbour-re", ".tar.gz"]);
        assert_eq!(
            super::in_fitted(whole, whole, &(8..14)),
            vec![8_usize..14; 1]
        );
    }

    #[test]
    fn a_marked_line_is_lit_where_its_word_stands_and_is_recorded_once_and_whole() {
        let text = super::Text::new().unwrap();
        let name = "holiday in the mountains";
        let (fill, ink) = (0xff00_ff00, 0xff00_0000);
        let mut bytes = vec![0_u8; 300 * 30 * 4];
        let ((), shown) = crate::shown_text::recording(Vec::new(), (1, (300, 30)), || {
            let mut canvas = super::Canvas::new(&mut bytes, 300, 30, 1);
            text.draw_in_keeping_end_marked(
                &mut canvas,
                super::Rect::new(0, 0, 300, 30),
                super::Align::Left,
                name,
                None,
                16.0,
                0xffff_ffff,
                &super::Marks {
                    ranges: std::slice::from_ref(&(11..14)),
                    fill,
                    ink,
                },
            );
        });
        let lit: Vec<i32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, pixel)| u32::from_ne_bytes(**pixel) == fill)
            .map(|(at, _)| (at % 300) as i32)
            .collect();
        let before = text.measure("holiday in ", 16.0);
        let behind = text.measure("holiday in the", 16.0);
        let (first, last) = (*lit.iter().min().unwrap(), *lit.iter().max().unwrap());
        assert!((first - before).abs() <= 1, "{first} {before}");
        assert!((last + 1 - behind).abs() <= 1, "{last} {behind}");
        assert_eq!(shown.lines().len(), 1);
        assert_eq!(&*shown.lines()[0].text, name);
    }

    #[test]
    fn a_name_shortened_before_its_suffix_is_recorded_whole() {
        let text = super::Text::new().unwrap();
        let name = format!("{}.tar.gz", "holiday-".repeat(20));
        let mut bytes = vec![0_u8; 120 * 30 * 4];
        let ((), shown) = crate::shown_text::recording(Vec::new(), (1, (120, 30)), || {
            let mut canvas = super::Canvas::new(&mut bytes, 120, 30, 1);
            text.draw_in_keeping_end(
                &mut canvas,
                super::Rect::new(0, 0, 120, 30),
                super::Align::Left,
                &name,
                Some(name.len() - ".tar.gz".len()),
                16.0,
                0xffff_ffff,
            );
        });
        let [line] = shown.lines() else {
            panic!("one line was drawn");
        };
        assert!(line.text.ends_with(".tar.gz") && line.text.len() < name.len());
        assert_eq!(line.whole.as_deref(), Some(name.as_str()));
    }

    #[test]
    fn a_path_shortened_from_its_start_keeps_its_end_and_is_recorded_whole() {
        let text = super::Text::new().unwrap();
        let path = format!("{}deepest", "folder/".repeat(20));
        let mut bytes = vec![0_u8; 120 * 30 * 4];
        let ((), shown) = crate::shown_text::recording(Vec::new(), (1, (120, 30)), || {
            let mut canvas = super::Canvas::new(&mut bytes, 120, 30, 1);
            text.draw_in_from_the_end(
                &mut canvas,
                super::Rect::new(0, 0, 120, 30),
                super::Align::Left,
                &path,
                16.0,
                0xffff_ffff,
            );
        });
        let [line] = shown.lines() else {
            panic!("one line was drawn");
        };
        assert!(line.text.starts_with(super::ELLIPSIS) && line.text.ends_with("/deepest"));
        assert_eq!(line.whole.as_deref(), Some(path.as_str()));
    }

    #[test]
    fn content_coverage_cancellation_keeps_the_original_complete_visit() {
        let text = super::Text::new().unwrap();
        let mut ordinary = Vec::new();
        let mut cancellable = Vec::new();
        text.lay_content(2, 40, "Complete ü label", 32.0, |x, y, ink| {
            ordinary.push((x, y, ink))
        });
        assert!(text.lay_content_cancellable(
            2,
            40,
            "Complete ü label",
            32.0,
            &|| false,
            |x, y, ink| cancellable.push((x, y, ink))
        ));
        assert_eq!(ordinary, cancellable);
        let count = std::cell::Cell::new(0);
        let mut partial = Vec::new();
        assert!(!text.lay_content_cancellable(
            2,
            40,
            "Complete ü label",
            32.0,
            &|| {
                count.set(count.get() + 1);
                count.get() > 3
            },
            |x, y, ink| partial.push((x, y, ink))
        ));
        assert!(partial.len() < ordinary.len());
    }

    use super::{
        masked, monospace_face, proportional_face, round_up, Align, Face, Ink, Text, BULLET,
        ELLIPSIS,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::theme::text_size;

    fn text() -> Text {
        Text::new().expect("the compiled-in font parses")
    }

    #[test]
    fn the_compiled_in_font_loads_and_has_real_line_metrics() {
        let text = text();
        assert!(text.line_height(text_size()) >= 13);
        assert!(
            text.line_height(24.0) > text.line_height(12.0),
            "a bigger size is a taller line"
        );
    }

    #[test]
    fn measuring_grows_with_the_string_and_is_zero_for_nothing() {
        let text = text();
        assert_eq!(text.measure("", text_size()), 0);
        let short = text.measure("report", text_size());
        let long = text.measure("report.txt", text_size());
        assert!(short > 0 && long > short);
        assert!(
            text.measure("iiii", text_size()) < text.measure("MMMM", text_size()),
            "this font is proportional"
        );
    }

    #[test]
    fn a_caret_walks_the_same_string_the_painter_does() {
        let text = text();
        let line = "Bilder/2026";
        assert_eq!(text.caret_offset(line, text_size(), 0), 0);
        let end = text.caret_offset(line, text_size(), line.len());
        assert!(
            (end - text.measure(line, text_size())).abs() <= 1,
            "the caret past the last letter stands at the end of the string"
        );
        let middle = text.caret_offset(line, text_size(), 6);
        assert!(middle > 0 && middle < text.measure(line, text_size()));
        assert_eq!(text.index_at_offset(line, text_size(), middle), 6);
        assert_eq!(text.index_at_offset(line, text_size(), -20), 0);
        assert_eq!(
            text.index_at_offset(line, text_size(), 10_000),
            line.len(),
            "past the end is the end"
        );
    }

    #[test]
    fn a_caret_index_inside_a_letter_counts_that_whole_letter() {
        let text = text();
        let line = "üö";
        let after_first = text.caret_offset(line, text_size(), 2);
        assert!(after_first > 0);
        assert_eq!(
            text.caret_offset(line, text_size(), 1),
            after_first,
            "an index inside a letter stands after the whole letter, never inside it"
        );
        assert_eq!(
            text.index_at_offset(line, text_size(), after_first),
            2,
            "and clicking there is the index between the two letters"
        );
        assert!(
            text.index_at_offset(line, text_size(), 1) == 0,
            "clicking the left half of a letter puts the caret before it"
        );
    }

    #[test]
    fn shortening_keeps_a_string_inside_the_room_it_was_given() {
        let text = text();
        let long = "a-very-long-directory-name-that-cannot-possibly-fit.tar.gz";
        let full = text.measure(long, text_size());
        assert_eq!(text.ellipsize(long, text_size(), full + 10), long);
        let shortened = text.ellipsize(long, text_size(), 80);
        assert!(shortened.ends_with(ELLIPSIS));
        assert!(text.measure(&shortened, text_size()) <= 80);
        assert!(long.starts_with(shortened.trim_end_matches(ELLIPSIS)));
        assert_eq!(text.ellipsize(long, text_size(), 0), "");
        assert_eq!(
            text.ellipsize(long, text_size(), 2),
            "",
            "no room for a letter and the ellipsis is no room at all"
        );
    }

    #[test]
    fn shortening_from_the_start_keeps_the_end_that_names_the_file() {
        let text = text();
        let path = "/home/somebody/projects/a-long-directory/notes/todo.txt";
        let full = text.measure(path, text_size());
        assert_eq!(text.ellipsize_start(path, text_size(), full + 10), path);
        for scale in [1, 2] {
            text.set_scale(scale);
            let shortened = text.ellipsize_start(path, text_size(), 90);
            assert!(shortened.starts_with(ELLIPSIS), "at a scale of {scale}");
            assert!(text.measure(&shortened, text_size()) <= 90);
            assert!(path.ends_with(shortened.trim_start_matches(ELLIPSIS)));
            assert!(shortened.ends_with("todo.txt"));
        }
        text.set_scale(1);
        assert_eq!(text.ellipsize_start(path, text_size(), 0), "");
        assert_eq!(
            text.ellipsize_start(path, text_size(), 2),
            "",
            "no room for a letter and the ellipsis is no room at all"
        );
    }

    #[test]
    fn shortening_keeps_the_same_letters_on_a_high_resolution_screen() {
        let text = text();
        let long = "chat-6-00000000000000000000000000000004";
        let room = 120;
        text.set_scale(1);
        let at_one = text.ellipsize(long, text_size(), room);
        assert!(at_one.ends_with(ELLIPSIS));
        let kept = |shortened: &str| shortened.chars().count() - 1;
        for scale in [2, 3] {
            text.set_scale(scale);
            let scaled = text.ellipsize(long, text_size(), room);
            assert!(scaled.ends_with(ELLIPSIS));
            assert!(text.measure(&scaled, text_size()) <= room);
            assert!(long.starts_with(scaled.trim_end_matches(ELLIPSIS)));
            assert!(
                kept(&scaled).abs_diff(kept(&at_one)) <= 1,
                "at a scale of {scale} the string keeps {} letters, against {} at one",
                kept(&scaled),
                kept(&at_one)
            );
        }
        text.set_scale(1);
    }

    #[test]
    fn a_passphrase_is_shown_as_one_bullet_for_each_character() {
        assert_eq!(masked(""), "");
        assert_eq!(masked("abc"), format!("{BULLET}{BULLET}{BULLET}"));
        assert_eq!(
            masked("äöü").chars().count(),
            3,
            "characters, not bytes, are what a reader counts"
        );
    }

    #[test]
    fn drawing_puts_ink_in_its_box_and_leaves_the_rest_alone() {
        let text = text();
        let mut bytes = vec![0_u8; 200 * 40 * 4];
        let mut canvas = Canvas::new(&mut bytes, 200, 40, 1);
        canvas.clear(0xff000000);
        let area = Rect::new(10, 10, 120, 20);
        let drawn = text.draw_in(
            &mut canvas,
            area,
            Align::Left,
            "Downloads",
            text_size(),
            0xffffffff,
        );
        assert!(!drawn.is_empty());
        assert_eq!(drawn.x, area.x);

        let ink = |area: Rect| {
            (area.y..area.bottom())
                .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
                .filter(|(x, y)| canvas.pixel(*x, *y) != 0xff000000)
                .count()
        };
        assert!(ink(area) > 0, "something was drawn");
        assert_eq!(ink(Rect::new(0, 0, 200, 10)), 0, "and stayed below the top");
        assert_eq!(ink(Rect::new(0, 30, 200, 10)), 0);
        assert_eq!(ink(Rect::new(140, 0, 60, 40)), 0);
    }

    #[test]
    fn an_emoji_keeps_its_own_colours_whatever_colour_the_text_is() {
        let text = text();
        let drawn = |colour: u32| {
            let mut bytes = vec![0_u8; 120 * 40 * 4];
            let mut canvas = Canvas::new(&mut bytes, 120, 40, 1);
            canvas.clear(0xff808080);
            text.draw_in(
                &mut canvas,
                Rect::new(0, 0, 120, 40),
                Align::Left,
                "😀",
                24.0,
                colour,
            );
            (0..40)
                .flat_map(|y| (0..120).map(move |x| (x, y)))
                .map(|(x, y)| canvas.pixel(x, y))
                .collect::<Vec<_>>()
        };
        let white = drawn(0xffffffff);
        assert_eq!(white, drawn(0xff000000), "the text colour does not tint it");
        assert!(
            white.iter().any(|pixel| {
                let (red, green, blue) = (pixel >> 16 & 0xff, pixel >> 8 & 0xff, pixel & 0xff);
                red > 200 && green > 150 && blue < 100
            }),
            "no yellow was drawn"
        );
    }

    #[test]
    fn alignment_moves_the_drawn_box_inside_its_area() {
        let text = text();
        let mut bytes = vec![0_u8; 200 * 40 * 4];
        let mut canvas = Canvas::new(&mut bytes, 200, 40, 1);
        let area = Rect::new(0, 0, 200, 20);
        let left = text.draw_in(
            &mut canvas,
            area,
            Align::Left,
            "4.2 GB",
            text_size(),
            0xffffffff,
        );
        let centre = text.draw_in(
            &mut canvas,
            area,
            Align::Centre,
            "4.2 GB",
            text_size(),
            0xffffffff,
        );
        let right = text.draw_in(
            &mut canvas,
            area,
            Align::Right,
            "4.2 GB",
            text_size(),
            0xffffffff,
        );
        assert_eq!(left.x, 0);
        assert!(left.x < centre.x && centre.x < right.x);
        assert_eq!(right.right(), area.right());
        assert_eq!(left.width, right.width);
    }

    #[test]
    fn text_too_wide_for_its_area_is_clipped_to_it() {
        let text = text();
        let mut bytes = vec![0_u8; 120 * 30 * 4];
        let mut canvas = Canvas::new(&mut bytes, 120, 30, 1);
        canvas.clear(0xff000000);
        let area = Rect::new(4, 4, 40, 20);
        text.draw_in(
            &mut canvas,
            area,
            Align::Left,
            "MMMMMMMMMMMMMMMM",
            text_size(),
            0xffffffff,
        );
        for y in 0..30 {
            for x in 0..120 {
                if !area.holds(f64::from(x), f64::from(y)) {
                    assert_eq!(canvas.pixel(x, y), 0xff000000, "ink escaped at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn text_on_a_high_resolution_screen_is_drawn_at_that_resolution() {
        let text = text();
        let line = "Downloads";
        // Rendered twice: once at one buffer pixel to the logical pixel, and
        // once at two. If the second were only the first stretched, doubling
        // the first would reproduce it exactly.
        let render = |scale: i32| {
            let (width, height) = (200 * scale, 40 * scale);
            let mut bytes = vec![0_u8; usize::try_from(width * height * 4).expect("a window")];
            {
                let mut canvas = Canvas::new(&mut bytes, width, height, scale);
                canvas.clear(0xff000000);
                text.draw_in(
                    &mut canvas,
                    Rect::new(10, 10, 180, 20),
                    Align::Left,
                    line,
                    text_size(),
                    0xffffffff,
                );
            }
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect::<Vec<u32>>()
        };
        let small = render(1);
        let large = render(2);
        assert_eq!(large.len(), small.len() * 4);

        let stretched = |x: usize, y: usize| small[(y / 2) * 200 + (x / 2)];
        let differs = (0..80)
            .flat_map(|y| (0..400).map(move |x| (x, y)))
            .filter(|(x, y)| large[y * 400 + x] != stretched(*x, *y))
            .count();
        assert!(
            differs > 200,
            "only {differs} pixels differ from a stretched copy, so nothing was gained"
        );

        text.set_scale(1);
        let logical = text.measure(line, text_size());
        text.set_scale(2);
        let scaled = text.measure(line, text_size());
        text.set_scale(1);
        assert!(
            (logical - scaled).abs() <= 1,
            "a string is {logical} wide on one monitor and {scaled} on the other"
        );
    }

    #[test]
    fn an_empty_area_draws_nothing_and_says_so() {
        let text = text();
        let mut bytes = vec![0_u8; 10 * 10 * 4];
        let mut canvas = Canvas::new(&mut bytes, 10, 10, 1);
        assert_eq!(
            text.draw_in(
                &mut canvas,
                Rect::EMPTY,
                Align::Left,
                "x",
                text_size(),
                0xffffffff
            ),
            Rect::EMPTY
        );
    }
    #[test]
    fn supported_faces_measure_carets_wrapping_and_output_scale_together() {
        use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        let text = text();
        let line = "Wi — a long filename Ångström.txt";
        let original = text.measure(line, text_size());
        for family in InterfaceFont::ALL {
            for size in TextSize::CHECKED {
                let mut snapshot = Snapshot::default();
                snapshot.preferences.interface_font = family;
                snapshot.preferences.text_size = size;
                appearance::adopt(snapshot);
                for scale in [1, 2, 3] {
                    text.set_scale(scale);
                    for (index, _) in line.char_indices() {
                        let offset = text.caret_offset(line, text_size(), index);
                        assert_eq!(text.index_at_offset(line, text_size(), offset), index);
                    }
                    for wrapped in super::wrap(&text, line, 130, text_size()) {
                        assert!(text.measure(&wrapped, text_size()) <= 130);
                    }
                }
                if size == TextSize::LARGEST {
                    assert!(text.measure(line, text_size()) > original);
                }
            }
        }
    }

    fn ink_laid_down(text: &Text, ink: Ink) -> u64 {
        let mut bytes = vec![0_u8; 60 * 24 * 4];
        let mut canvas = Canvas::new(&mut bytes, 60, 24, 1);
        canvas.clear(0xff000000);
        text.draw_ink(&mut canvas, 2.0, 17.0, "flow", 13.0, ink);
        (0..60)
            .flat_map(|x| (0..24).map(move |y| (x, y)))
            .map(|(x, y)| u64::from(canvas.pixel(x, y) & 0xff))
            .sum()
    }

    #[test]
    fn a_faded_line_lays_down_less_ink_than_a_solid_one() {
        let text = text();
        let solid = ink_laid_down(&text, Ink::solid(0xffffffff));
        let faint = ink_laid_down(&text, Ink::faded(0xffffffff, 0.3));
        assert!(solid > 0);
        assert!(faint > 0 && faint < solid / 2, "{faint} against {solid}");
        assert_eq!(
            ink_laid_down(&text, Ink::faded(0xffffffff, 0.0)),
            0,
            "nothing at all is nothing drawn"
        );
    }

    #[test]
    fn a_line_drawn_at_a_whole_position_is_the_line_drawn_by_the_grid_methods() {
        let text = text();
        let drawn = |real: bool| {
            let mut bytes = vec![0_u8; 80 * 30 * 4];
            let mut canvas = Canvas::new(&mut bytes, 80, 30, 2);
            canvas.clear(0xff000000);
            let pen = if real {
                text.draw_ink(&mut canvas, 3.0, 12.0, "Ab", 9.0, Ink::solid(0xffffffff))
            } else {
                text.draw(&mut canvas, 3, 12, "Ab", 9.0, 0xffffffff)
            };
            (pen, bytes)
        };
        assert_eq!(drawn(true), drawn(false));
    }

    #[test]
    fn a_label_half_a_pixel_along_moves_by_a_buffer_pixel_on_a_doubled_screen() {
        let text = text();
        let leftmost = |x: f64| {
            let mut bytes = vec![0_u8; 80 * 40 * 4];
            let mut canvas = Canvas::new(&mut bytes, 80, 40, 2);
            canvas.clear(0xff000000);
            text.draw_ink(&mut canvas, x, 14.0, "l", 13.0, Ink::solid(0xffffffff));
            (0..80)
                .find(|column| (0..40).any(|row| canvas.pixel(*column, row) != 0xff000000))
                .expect("some ink")
        };
        assert_eq!(leftmost(4.5), leftmost(4.0) + 1);
    }

    #[test]
    fn sizes_a_slow_zoom_passes_through_share_their_glyphs() {
        let text = text();
        // A fortieth of a buffer pixel apart: one raster size, so one entry.
        let first = text.layout_line("a", 13.0);
        let same = text.layout_line("a", 13.0 + 1.0 / 40.0 - 0.001);
        assert!(std::sync::Arc::ptr_eq(&first, &same));
        let other = text.layout_line("a", 13.1);
        assert!(!std::sync::Arc::ptr_eq(&first, &other));
        assert!(
            text.glyphs.borrow().is_empty(),
            "measurement does no outline work"
        );
    }

    #[test]
    fn the_glyph_cache_stops_growing_at_its_ceiling() {
        let text = text();
        // Each step is one twentieth of a pixel larger: a distinct raster size.
        for step in 0..(super::MAX_CACHED_GLYPHS + 10) {
            text.lay_content(0, 0, "a", 4.0 + step as f32 / 20.0, |_, _, _| {});
            assert!(text.glyphs.borrow().len() <= super::MAX_CACHED_GLYPHS);
            assert!(text.mask_bytes.get() <= super::MAX_CACHED_MASK_BYTES);
        }
    }

    #[test]
    fn the_face_says_which_characters_it_can_draw() {
        let text = text();
        assert!(text.can_draw("C\u{266f}4 \u{2026} \u{00c5}ngstr\u{00f6}m"));
        assert!(
            !text.can_draw("\u{10fffd}"),
            "a private-use character is a box"
        );
        assert!(text.can_draw(""), "nothing at all needs no glyph");
    }

    #[test]
    fn content_text_is_the_same_whatever_the_window_and_the_desktop_prefer() {
        use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        let text = text();
        let laid = |text: &Text| {
            let mut covered = Vec::new();
            text.lay_content(10, 40, "Title", 32.0, |x, y, coverage| {
                covered.push((x, y, coverage));
            });
            (
                text.content_width("Title", 32.0),
                text.content_line_height(32.0),
                covered,
            )
        };
        let plain = laid(&text);
        let mut snapshot = Snapshot::default();
        snapshot.preferences.interface_font = InterfaceFont::Serif;
        snapshot.preferences.text_size = TextSize::LARGEST;
        appearance::adopt(snapshot);
        text.set_scale(3);
        assert_eq!(
            laid(&text),
            plain,
            "a movie is the same movie on every desktop"
        );
        assert!(
            text.measure("Title", 32.0) != plain.0,
            "while the window's own text follows the preference"
        );
    }

    #[test]
    fn content_text_is_set_in_the_face_it_was_given_and_parses_it_once() {
        let serif = Face::DejavuSerif
            .proportional_bytes()
            .expect("DejaVu Serif is compiled in");
        let sans = text().content_layout_line("Title", 32.0);
        let first = Text::for_content(serif).expect("the face reads");
        let set = first.content_layout_line("Title", 32.0);
        assert!(set
            .glyphs
            .iter()
            .all(|glyph| glyph.face == first.own_shape.id));
        assert_ne!(set.glyphs[0].face, sans.glyphs[0].face);
        assert_ne!(set.width, sans.width, "serif letters are not sans letters");
        let again = Text::for_content(serif).expect("the face reads");
        assert!(
            std::ptr::eq(first.own_shape, again.own_shape),
            "a face given twice is parsed once"
        );
        let mask = first
            .layout_glyph_mask(&set.glyphs[0], 32.0)
            .expect("the letter is drawn");
        assert!(mask.mask.iter().any(|coverage| *coverage > 128));
        assert!(Text::for_content(b"not a face").is_err());
    }

    #[test]
    fn content_text_lands_on_its_baseline_and_within_its_width() {
        let text = text();
        let width = text.content_width("Hello", 20.0);
        let height = text.content_line_height(20.0);
        assert!(width > 20 && height >= 20, "{width} by {height}");
        let mut covered = Vec::new();
        text.lay_content(5, 30, "Hello", 20.0, |x, y, coverage| {
            assert!(coverage > 0);
            covered.push((x, y));
        });
        assert!(!covered.is_empty());
        assert!(covered.iter().all(|(x, _)| (5..=5 + width).contains(x)));
        assert!(covered
            .iter()
            .all(|(_, y)| *y < 30 + height / 2 && *y > 30 - height));
        assert!(
            covered.iter().any(|(_, y)| *y == 29),
            "letters stand on the baseline"
        );
    }

    #[test]
    fn a_message_is_broken_into_lines_that_fit() {
        let font = Text::new().unwrap();
        let lines = super::wrap(
            &font,
            "This device needs an administrator, and nothing could ask for one.",
            210,
            crate::theme::text_size(),
        );
        assert!(lines.len() > 1);
        for line in &lines {
            assert!(
                font.measure(line, crate::theme::text_size()) <= 210,
                "{line:?} is too long"
            );
        }
        assert_eq!(
            lines.join(" "),
            "This device needs an administrator, and nothing could ask for one."
        );
    }

    #[test]
    fn the_breaks_a_message_already_has_are_kept() {
        let font = Text::new().unwrap();
        let lines = super::wrap(&font, "One.\n\nTwo.", 400, crate::theme::text_size());
        assert_eq!(
            lines,
            vec!["One.".to_owned(), String::new(), "Two.".to_owned()]
        );
    }

    #[test]
    fn one_word_longer_than_the_line_is_broken_rather_than_run_off() {
        let long = "a".repeat(200);
        let font = Text::new().unwrap();
        let lines = super::wrap(&font, &long, 100, crate::theme::text_size());
        assert!(lines.len() > 1);
        for line in &lines {
            assert!(
                font.measure(line, crate::theme::text_size()) <= 100,
                "{} characters",
                line.chars().count()
            );
        }
        assert_eq!(lines.concat(), long);
    }

    /// Small text must wrap at its own font size, not body size, so extra lines do not inflate
    /// scroll extent and push Disconnect out of reported controls.
    #[test]
    fn a_smaller_size_wraps_the_same_message_into_no_more_lines() {
        let font = Text::new().unwrap();
        let message = "Disconnect before editing or forgetting this location. \
                       Forget removes only the saved entry.";
        let body = super::wrap(&font, message, 260, crate::theme::text_size());
        let small = super::wrap(&font, message, 260, crate::theme::small_text_size());
        assert!(
            small.len() <= body.len(),
            "small text wrapped into {} lines against the body size's {}",
            small.len(),
            body.len()
        );
        for line in &small {
            assert!(font.measure(line, crate::theme::small_text_size()) <= 260);
        }
        assert_eq!(small.concat().replace(' ', ""), message.replace(' ', ""));
    }
    #[test]
    fn a_wrap_given_few_lines_keeps_the_rest_on_its_last_for_the_ellipsis() {
        let font = Text::new().unwrap();
        let size = crate::theme::heading_text_size();
        let long = "Parliament passes the budget after a long night of debate \
                    that went on until the morning and beyond";
        let all = super::wrap(&font, long, 300, size);
        assert!(all.len() > 2, "{all:?}");
        let two = super::wrap_lines(&font, long, 300, size, 2);
        assert_eq!(two.len(), 2);
        assert_eq!(two[0], all[0], "the first line is the ordinary first line");
        assert!(font.measure(&two[0], size) <= 300);
        assert_eq!(
            two[1],
            all[1..].join(" "),
            "the last line holds the rest, for the painter to shorten"
        );
        assert_eq!(
            super::wrap_lines(&font, "Short headline", 400, size, 2),
            ["Short headline"],
            "a line that fits is one line"
        );
        assert_eq!(super::wrap_lines(&font, long, 300, size, 9), all);
        assert!(super::wrap_lines(&font, long, 300, size, 0).is_empty());
    }

    #[test]
    fn a_line_of_wide_characters_is_broken_on_a_character_edge() {
        let font = Text::new().unwrap();
        let lines = super::wrap(&font, &"ü".repeat(60), 100, crate::theme::text_size());
        assert!(lines.iter().all(|line| !line.is_empty()));
        assert_eq!(lines.concat().chars().count(), 60);
    }

    struct Squares(std::sync::Arc<std::sync::Mutex<Vec<char>>>);

    impl super::Fallback for Squares {
        fn glyph(&self, character: char, size: f32) -> Option<super::Glyph> {
            self.0.lock().expect("the list").push(character);
            let side = (size / 2.0) as i32;
            Some(super::Glyph {
                mask: vec![u8::MAX; usize::try_from(side * side).expect("a small square")],
                width: side,
                height: side,
                left: 1,
                top: -side,
                advance: (side + 2) as f32,
                color: None,
            })
        }
    }

    #[test]
    fn a_character_no_face_has_is_drawn_by_the_fallback_and_nothing_else_is_asked() {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let text = text().with_fallback(Squares(asked.clone()));
        assert_eq!(
            text.measure("flow", 20.0),
            self::text().measure("flow", 20.0),
            "what the face has is the face's"
        );
        // No face SeedDesk carries has a glyph for this ideograph.
        let ideograph = "\u{4e00}";
        assert_eq!(text.measure(ideograph, 20.0), 12, "the fallback's advance");
        let mut bytes = vec![0_u8; 40 * 40 * 4];
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        text.draw(&mut canvas, 5, 30, ideograph, 20.0, 0xffffffff);
        assert_eq!(canvas.pixel(6, 20), 0xffffffff, "the square's top left");
        assert_eq!(canvas.pixel(15, 29), 0xffffffff, "and its bottom right");
        assert_eq!(canvas.pixel(16, 29), 0xff000000);
        assert_eq!(canvas.pixel(6, 30), 0xff000000, "it stands on the baseline");
        assert_eq!(
            *asked.lock().expect("the list"),
            ['\u{4e00}'],
            "asked once, about the one character no face has"
        );
    }

    #[test]
    fn an_original_face_is_drawn_only_while_the_original_font_is_chosen() {
        use seeddesk_ui::appearance::{self, InterfaceFont, MonospaceFont, Snapshot};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        let monospace = Text::with_original(MonospaceFont::Regular.bytes()).expect("a face");
        let plain = text();
        appearance::adopt(Snapshot::default());
        assert_eq!(
            monospace.measure("iiii", 20.0),
            monospace.measure("MMMM", 20.0),
            "the original face is the monospace one"
        );
        assert!(plain.measure("iiii", 20.0) < plain.measure("MMMM", 20.0));
        for family in [InterfaceFont::Sans, InterfaceFont::Serif] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.interface_font = family;
            appearance::adopt(snapshot);
            assert_eq!(
                monospace.measure("iiii MMMM", 20.0),
                plain.measure("iiii MMMM", 20.0),
                "the person's choice of {family:?} is every window's"
            );
        }
    }

    #[test]
    fn a_theme_s_faces_set_the_body_headings_numerals_and_code() {
        use seeddesk_ui::appearance::theme::{Faces, Published, Theme, ThemeName};
        use seeddesk_ui::appearance::{self, Accent, Snapshot};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        appearance::adopt(Snapshot::default());
        let plain = text();
        let code = Text::monospace().expect("the compiled-in monospace face");
        let label = "Start 12:34";
        let original = [
            plain.measure(label, 20.0),
            plain.heading().measure(label, 20.0),
            plain.display().measure(label, 20.0),
        ];
        assert_eq!(original[1], original[0], "Original sets headings as body");
        assert_eq!(original[2], original[0], "and numerals as body");
        let original_code = code.measure("iiii", 20.0);

        let mut theme = Theme::original();
        theme.name = "faces".to_owned();
        theme.label = "Faces".to_owned();
        theme.typography.faces = Faces {
            interface: Face::Cabin,
            heading: Face::SpaceGrotesk,
            display: Face::Orbitron,
            monospace: Face::JetbrainsMono,
        };
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new("faces").expect("a name");
        snapshot.theme = Some(std::sync::Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme,
        }));
        appearance::adopt(snapshot);
        let themed = [
            plain.measure(label, 20.0),
            plain.heading().measure(label, 20.0),
            plain.display().measure(label, 20.0),
        ];
        for (index, role) in ["body", "heading", "numerals"].iter().enumerate() {
            assert_ne!(themed[index], original[index], "the theme sets the {role}");
        }
        assert_ne!(themed[0], themed[1]);
        assert_ne!(themed[1], themed[2]);
        assert_eq!(
            code.measure("iiii", 20.0),
            code.measure("MMMM", 20.0),
            "JetBrains Mono keeps code in columns"
        );
        assert_ne!(code.measure("iiii", 20.0), original_code);
        assert_eq!(
            code.display().measure("iiii", 20.0),
            code.measure("iiii", 20.0),
            "monospace text sets its numerals in its own face"
        );
        // Orbitron writes Latin only: a letter it lacks comes from the
        // text's own face rather than as a box.
        assert_eq!(
            proportional_face(Face::Orbitron).map(|font| font.glyph_index('Ж')),
            Some(None)
        );
        assert_eq!(
            plain.display().measure("Ж", 20.0),
            measured_in(Face::DejavuSans, 'Ж')
        );
    }

    #[test]
    fn a_numerals_text_is_set_and_pressed_in_the_face_for_numerals() {
        use seeddesk_ui::appearance::theme::{Faces, Published, Theme, ThemeName};
        use seeddesk_ui::appearance::{self, Accent, InterfaceFont, Snapshot};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        appearance::adopt(Snapshot::default());
        let plain = text();
        let numerals = plain.numerals();
        let code = Text::monospace().expect("the compiled-in monospace face");
        let line = "12+34";
        assert_eq!(numerals.measure(line, 20.0), plain.measure(line, 20.0));
        let keys = [plain.layout_key(), numerals.layout_key(), code.layout_key()];

        let mut theme = Theme::original();
        theme.name = "numerals".to_owned();
        theme.typography.faces = Faces {
            interface: Face::Cabin,
            display: Face::Orbitron,
            monospace: Face::JetbrainsMono,
            ..Faces::ORIGINAL
        };
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new("numerals").expect("a name");
        snapshot.theme = Some(std::sync::Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme,
        }));
        appearance::adopt(snapshot.clone());
        assert_eq!(
            numerals.measure(line, 20.0),
            plain.display().measure(line, 20.0)
        );
        assert_ne!(numerals.measure(line, 20.0), plain.measure(line, 20.0));
        assert_eq!(
            numerals.line_height(20.0),
            plain.display().line_height(20.0)
        );
        let fourth = numerals.caret_offset(line, 20.0, 3);
        let fifth = numerals.caret_offset(line, 20.0, 4);
        assert!(fifth > fourth);
        assert_eq!(numerals.index_at_offset(line, 20.0, fourth + 1), 3);
        assert_eq!(numerals.index_at_offset(line, 20.0, fifth - 1), 4);
        assert_eq!(
            numerals.numerals().measure(line, 20.0),
            numerals.measure(line, 20.0)
        );
        assert_eq!(
            code.numerals().measure("iiii", 20.0),
            code.measure("MMMM", 20.0),
            "a monospace text's numerals keep its columns"
        );
        let themed = [plain.layout_key(), numerals.layout_key(), code.layout_key()];
        for (index, (before, after)) in keys.iter().zip(&themed).enumerate() {
            assert_ne!(
                before, after,
                "text {index} is measured again under the theme"
            );
        }

        snapshot.preferences.interface_font = InterfaceFont::Serif;
        appearance::adopt(snapshot);
        assert_ne!(
            plain.layout_key(),
            themed[0],
            "and for the person's own font"
        );
        assert_eq!(code.layout_key(), themed[2], "which code does not follow");
    }

    fn measured_in(face: Face, character: char) -> i32 {
        round_up(advance_in(
            proportional_face(face).expect("a bundled face"),
            character,
        ))
    }

    fn advance_in(font: &super::FontFace<'_>, character: char) -> f32 {
        let glyph = font.glyph_index(character).expect("the face has it");
        font.glyph_metrics(glyph, 20.0)
            .expect("its metrics")
            .advance
    }

    #[test]
    fn every_face_a_theme_may_name_parses_and_keeps_its_kind() {
        for face in Face::BUNDLED
            .into_iter()
            .filter(|face| *face != Face::Original)
        {
            let (own_kind, other_kind) = if face.is_monospace() {
                (monospace_face(face), proportional_face(face))
            } else {
                (proportional_face(face), monospace_face(face))
            };
            assert!(
                other_kind.is_none(),
                "{face:?} sets text of its own kind only"
            );
            let font = own_kind.unwrap_or_else(|| panic!("{face:?} parses"));
            let narrow = advance_in(font, 'i');
            let wide = advance_in(font, 'W');
            assert_eq!(
                (narrow - wide).abs() < f32::EPSILON,
                face.is_monospace(),
                "{face:?}: i is {narrow} wide and W {wide}"
            );
            for character in "AZaz09:".chars() {
                assert!(
                    font.glyph_index(character).is_some(),
                    "{face:?} {character}"
                );
            }
        }
    }
}

#[cfg(test)]
mod wrapping_checkpoints {
    use super::*;
    #[test]
    fn resumed_wrapping_preserves_spaces_blank_lines_and_utf8() {
        let font = Text::new().unwrap();
        for source in [
            "",
            "a  b ",
            "a \u{301}b",
            "\n\nend\n",
            "résumé世界abcdefghijk rest",
            "one\r\ntwo\rthree\r\n\r\nend",
        ] {
            let complete = wrap(&font, source, 34, 12.0);
            let mut lines = wrapped_lines(&font, source.chars(), 34, 12.0, WrapState::default());
            let first = lines.next().unwrap();
            let (input, state) = lines.checkpoint();
            let remaining: String = input.clone().collect();
            assert!(text_layout::is_grapheme_boundary(
                source,
                source.len() - remaining.len()
            ));
            let mut resumed = vec![first];
            resumed.extend(wrapped_lines(&font, input, 34, 12.0, state));
            assert_eq!(resumed, complete);
        }
        assert_eq!(wrap(&font, "a  b ", 500, 12.0), ["a  b "]);
        assert_eq!(wrap(&font, "\n\nend\n", 500, 12.0), ["", "", "end", ""]);
        assert_eq!(
            wrap(&font, "one\r\ntwo\rthree\r\n\r\nend\r", 500, 12.0),
            ["one", "two", "three", "", "end", ""]
        );
    }
}

#[cfg(test)]
mod international_tests {
    use super::*;
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot};

    #[test]
    fn retained_layout_faces_are_worker_safe_and_outlive_text_and_theme_changes() {
        fn worker_safe<T: Send + Sync>() {}
        worker_safe::<FontFace<'static>>();
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        let mut snapshot = Snapshot::default();
        snapshot.preferences.interface_font = InterfaceFont::Serif;
        appearance::adopt(snapshot);
        let text = Text::with_original(include_bytes!(
            "../../../seeddesk-text/fonts/DejaVuSansMono.ttf"
        ))
        .unwrap();
        let line = text.layout_line("A سلام क्षि 中文 👩\u{200d}💻", 24.0);
        let own = text.content_layout_line("B", 24.0);
        let mut faces = HashMap::new();
        for face in text.layout_faces_snapshot() {
            assert!(faces.insert(face.id, face).is_none());
        }
        for glyph in line.glyphs.iter().chain(&own.glyphs) {
            let face = text.layout_face(glyph.face).unwrap();
            assert_eq!(face.id, glyph.face);
            assert_eq!(faces[&glyph.face].id, glyph.face);
        }
        assert!(faces.len() >= 4);
        let before: Vec<_> = line
            .glyphs
            .iter()
            .map(|glyph| faces[&glyph.face].glyph_metrics(glyph.glyph, 24.0))
            .collect();
        assert!(text.glyphs.borrow().is_empty());
        assert_eq!(text.mask_bytes.get(), 0);
        assert!(text
            .layout_face(FaceId(LEGACY_BASE | u64::from(u32::from('a'))))
            .is_none());
        appearance::adopt(Snapshot::default());
        let later_faces = text.layout_faces_snapshot();
        for glyph in &line.glyphs {
            assert_eq!(text.layout_face(glyph.face).unwrap().id, glyph.face);
            assert!(later_faces.iter().any(|face| face.id == glyph.face));
        }
        drop(text);
        let after: Vec<_> = line
            .glyphs
            .iter()
            .map(|glyph| faces[&glyph.face].glyph_metrics(glyph.glyph, 24.0))
            .collect();
        assert_eq!(after, before);
        assert!(after.iter().all(Option::is_some));
    }

    #[test]
    fn uncached_lines_match_native_geometry_without_reading_or_retaining_source_in_the_lru() {
        let text = Text::new().unwrap();
        let reference = Text::new().unwrap();
        for scale in [1, 2] {
            text.set_scale(scale);
            reference.set_scale(scale);
            for source in ["sensitive fixture", "سلام אבג", "אב\u{2029}גד"] {
                for size in [13.01, 19.125] {
                    let expected = reference.layout_line(source, size);
                    let warm = text.layout_line("public label", size);
                    let (entries, bytes, builds) = {
                        let cache = text.layouts.borrow();
                        (cache.len, cache.bytes, cache.builds)
                    };
                    for _ in 0..3 {
                        let actual = text.layout_uncached_line(source, size);
                        assert_eq!(*actual, *expected);
                    }
                    let cache = text.layouts.borrow();
                    assert_eq!(cache.len, entries);
                    assert_eq!(cache.bytes, bytes);
                    assert_eq!(cache.builds, builds + 3);
                    assert!(cache.entries().all(|entry| &*entry.text == "public label"));
                    drop(cache);
                    assert!(Arc::ptr_eq(&warm, &text.layout_line("public label", size)));
                }
            }
        }
    }

    #[test]
    fn international_redraw_reuses_the_same_layout_and_indexed_masks() {
        let text = Text::new().unwrap();
        let source = "سلام אבג e\u{301} क्षि 中文かな한글 👩\u{200d}💻";
        let first = text.layout_line(source, 22.0);
        let measured = text.measure(source, 22.0);
        let builds = text.layouts.borrow().builds;
        let mut pixels = vec![0; 900 * 70 * 4];
        let mut canvas = Canvas::new(&mut pixels, 900, 70, 1);
        text.draw(&mut canvas, 5, 45, source, 22.0, 0xffffffff);
        let glyphs = text.glyphs.borrow().len();
        let bytes = text.mask_bytes.get();
        let before = pixels.clone();
        for _ in 0..16 {
            let mut canvas = Canvas::new(&mut pixels, 900, 70, 1);
            canvas.clear(0);
            assert_eq!(
                text.draw(&mut canvas, 5, 45, source, 22.0, 0xffffffff),
                round(first.width)
            );
            assert_eq!(text.measure(source, 22.0), measured);
            assert!(Arc::ptr_eq(&first, &text.layout_line(source, 22.0)));
        }
        assert_eq!(before, pixels);
        assert_eq!(text.layouts.borrow().builds, builds);
        assert_eq!(text.glyphs.borrow().len(), glyphs);
        assert_eq!(text.mask_bytes.get(), bytes);
        assert!(glyphs > 0 && bytes > 0);
        assert!(text.glyphs.borrow().keys().any(|k| k.face == fonts::CJK));
    }
    #[test]
    fn themes_roles_hints_and_output_scale_invalidate_layout_and_mask_identity() {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        appearance::adopt(Snapshot::default());
        let text = Text::new().unwrap();
        let source = "AV 中文";
        let original = text.layout_line(source, 20.0);
        let hinted = text.layout_line_with(source, 20.0, Direction::Auto, Some("ja"));
        assert!(!Arc::ptr_eq(&original, &hinted));
        let rtl = text.layout_line_with(source, 20.0, Direction::RightToLeft, None);
        assert!(!Arc::ptr_eq(&original, &rtl));
        text.set_scale(2);
        let scaled = text.layout_line(source, 20.0);
        assert!(!Arc::ptr_eq(&original, &scaled));
        assert!((scaled.width - original.width).abs() < 0.01);
        let mut snapshot = Snapshot::default();
        snapshot.preferences.interface_font = InterfaceFont::Serif;
        appearance::adopt(snapshot);
        let serif = text.layout_line(source, 20.0);
        assert!(!Arc::ptr_eq(&scaled, &serif));
        assert_ne!(scaled.glyphs[0].face, serif.glyphs[0].face);
        let body = text.layout_as(
            Some(FaceRole::Interface),
            source,
            20.0,
            Direction::Auto,
            None,
            true,
        );
        let heading = text.layout_as(
            Some(FaceRole::Heading),
            source,
            20.0,
            Direction::Auto,
            None,
            true,
        );
        assert!(!Arc::ptr_eq(&body, &heading));
        let g = &scaled.glyphs[0];
        text.positioned_mask(g, 20.0, Some(FaceRole::Interface), 1)
            .unwrap();
        text.positioned_mask(g, 40.0, Some(FaceRole::Interface), 2)
            .unwrap();
        text.positioned_mask(g, 40.0, Some(FaceRole::Heading), 2)
            .unwrap();
        assert_eq!(text.glyphs.borrow().len(), 3);
        text.set_scale(1);
        appearance::adopt(Snapshot::default());
        assert!(Arc::ptr_eq(&original, &text.layout_line(source, 20.0)));
    }
    #[test]
    fn text_without_a_direction_of_its_own_follows_a_right_to_left_layout() {
        use seeddesk_locale::{presentation::with_layout_direction, LayoutDirection::RightToLeft};
        let text = Text::new().unwrap();
        let leftmost = |line: &LineLayout| {
            line.glyphs
                .iter()
                .min_by(|a, b| a.x.total_cmp(&b.x))
                .unwrap()
                .source
                .start
        };
        assert_eq!(leftmost(&text.layout_line("12 + 3", 20.0)), 0);
        // A right-to-left paragraph puts its last number at the left.
        let mirrored = with_layout_direction(RightToLeft, || text.layout_line("12 + 3", 20.0));
        assert_eq!(leftmost(&mirrored), 5);
        let own = with_layout_direction(RightToLeft, || text.layout_line("ab 12", 20.0));
        assert_eq!(
            leftmost(&own),
            0,
            "text with a direction of its own keeps it"
        );
    }
    #[test]
    fn start_and_end_stand_where_the_layout_direction_puts_them() {
        use seeddesk_locale::{presentation::with_layout_direction, LayoutDirection::RightToLeft};
        let sides = || {
            [
                Align::Start,
                Align::End,
                Align::Left,
                Align::Right,
                Align::Centre,
            ]
            .map(Align::physical)
        };
        assert_eq!(
            sides(),
            [
                Align::Left,
                Align::Right,
                Align::Left,
                Align::Right,
                Align::Centre
            ]
        );
        assert_eq!(
            with_layout_direction(RightToLeft, sides),
            [
                Align::Right,
                Align::Left,
                Align::Left,
                Align::Right,
                Align::Centre
            ]
        );
    }
    #[test]
    fn wrapping_ellipsis_and_masking_keep_complete_original_graphemes() {
        let text = Text::new().unwrap();
        let source = "e\u{301}👩\u{200d}💻क्षि中文";
        let lines = wrap(&text, source, 26, 20.0);
        assert_eq!(lines.concat(), source);
        let mut byte = 0;
        for line in lines {
            byte += line.len();
            assert!(text_layout::grapheme_boundaries(source).contains(&byte));
        }
        let short = text.ellipsize(source, 20.0, 75);
        assert!(short.ends_with(ELLIPSIS));
        assert!(text_layout::grapheme_boundaries(source)
            .contains(&short.trim_end_matches(ELLIPSIS).len()));
        assert!(text.measure(&short, 20.0) <= 75);
        assert_eq!(masked("e\u{301}👩\u{200d}💻क्षि").chars().count(), 3);
        for byte in 1..3 {
            assert_eq!(
                text.caret_offset("e\u{301}x", 20.0, byte),
                text.caret_offset("e\u{301}x", 20.0, 3)
            );
        }
    }
    #[test]
    fn a_shortened_name_keeps_its_suffix_whole() {
        let text = Text::new().unwrap();
        let name = "a-very-long-holiday-photograph-name-from-the-beach.jar";
        let end = name.rfind('.').unwrap();
        let width = text.measure(name, 20.0) / 2;
        let short = text.ellipsize_keeping_end(name, end, 20.0, width);
        assert!(short.ends_with(&format!("{ELLIPSIS}.jar")), "{short}");
        assert!(short.starts_with("a-very"), "{short}");
        assert!(text.measure(&short, 20.0) <= width);
        assert_eq!(
            text.ellipsize_keeping_end(name, end, 20.0, text.measure(name, 20.0)),
            name,
            "a name that fits is left alone"
        );
        let narrow = text.measure(&format!("{ELLIPSIS}.jar"), 20.0) - 1;
        let cut = text.ellipsize_keeping_end(name, end, 20.0, narrow);
        assert!(cut.starts_with(ELLIPSIS) && cut.ends_with("ar"), "{cut}");
        assert!(text.measure(&cut, 20.0) <= narrow);
        assert_eq!(
            text.ellipsize_keeping_end(name, 0, 20.0, width),
            text.ellipsize(name, 20.0, width),
            "nothing to keep is the ordinary shortening"
        );
    }
    #[test]
    fn content_shaping_is_independent_of_theme_and_device_scale() {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        let text = Text::new().unwrap();
        let source = "سلام 中文 👩\u{200d}💻";
        let mut first = Vec::new();
        text.lay_content(0, 30, source, 24.0, |x, y, a| first.push((x, y, a)));
        let width = text.content_width(source, 24.0);
        let mut snapshot = Snapshot::default();
        snapshot.preferences.interface_font = InterfaceFont::Serif;
        appearance::adopt(snapshot);
        text.set_scale(3);
        let mut second = Vec::new();
        text.lay_content(0, 30, source, 24.0, |x, y, a| second.push((x, y, a)));
        assert_eq!(first, second);
        assert_eq!(width, text.content_width(source, 24.0));
    }
}

#[cfg(test)]
mod wrapping_work_tests {
    use super::*;
    #[derive(Clone)]
    struct Counted<'a> {
        source: std::str::Chars<'a>,
        steps: std::rc::Rc<Cell<usize>>,
    }
    impl Iterator for Counted<'_> {
        type Item = char;
        fn next(&mut self) -> Option<char> {
            self.steps.set(self.steps.get() + 1);
            self.source.next()
        }
    }
    #[test]
    fn long_clusters_and_wide_lines_bound_source_visits_and_candidate_layouts() {
        for source in [
            format!("e{}x", "\u{301}".repeat(4096)),
            "word ".repeat(4096),
        ] {
            let text = Text::new().unwrap();
            let steps = std::rc::Rc::new(Cell::new(0));
            let iter = Counted {
                source: source.chars(),
                steps: steps.clone(),
            };
            let output: Vec<_> =
                wrapped_lines(&text, iter, i32::MAX, 20.0, WrapState::default()).collect();
            assert_eq!(output, std::slice::from_ref(&source));
            assert!(
                steps.get() < source.chars().count() * 8 + 16,
                "{} source visits",
                steps.get()
            );
            assert!(
                text.layouts.borrow().builds <= 32,
                "{} candidate layouts",
                text.layouts.borrow().builds
            );
        }
    }
}

#[cfg(test)]
mod paragraph_painter_tests {
    use super::*;
    #[test]
    fn retained_layout_keys_follow_font_configuration_without_object_addresses() {
        struct Missing;
        impl Fallback for Missing {
            fn glyph(&self, _: char, _: f32) -> Option<Glyph> {
                None
            }
        }
        let first = Text::new().unwrap();
        let key = first.layout_key();
        assert_eq!(key, Text::new().unwrap().layout_key());
        let moved = Box::new(first);
        assert_eq!(key, moved.layout_key());
        assert_ne!(key, moved.numerals().layout_key());
        assert_ne!(key, Text::monospace().unwrap().layout_key());
        let original =
            Text::with_original(seeddesk_ui::appearance::MonospaceFont::Regular.bytes()).unwrap();
        assert_ne!(key, original.layout_key());
        let extra = Text::new()
            .unwrap()
            .with_face_fallback(fonts::MATH_BYTES, 0)
            .unwrap();
        assert_ne!(key, extra.layout_key());
        let custom = Text::new().unwrap().with_fallback(Missing);
        assert_ne!(key, custom.layout_key());
        let custom_key = custom.layout_key();
        let replaced = custom.with_fallback(Missing);
        assert_ne!(custom_key, replaced.layout_key());
        assert_eq!(key, moved.layout_key());
        moved.set_scale(2);
        assert_ne!(key, moved.layout_key());
        moved.set_scale(1);
        assert_eq!(key, moved.layout_key());
    }
    #[test]
    fn retained_paragraph_geometry_drives_paint_hit_selection_and_masks() {
        let text = Text::new().unwrap();
        let source = "first \u{2067}abc אבג 123\u{2069} last";
        let paragraph = text.layout_paragraph(Arc::from(source), Direction::Auto);
        let start = source.find("abc").unwrap();
        let end = source.find(" last").unwrap();
        let line = text
            .layout_paragraph_line(&paragraph, start..end, 24.0, None)
            .unwrap();
        assert_eq!(line.source_len, source.len());
        assert!(line
            .clusters
            .iter()
            .all(|c| c.source.start >= start && c.source.end <= end));
        for stop in &line.carets {
            assert!((line.caret_x(line.hit_test(stop.x)).unwrap() - stop.x).abs() < 0.001);
        }
        let mut pixels = vec![0; 500 * 70 * 4];
        let mut canvas = Canvas::new(&mut pixels, 500, 70, 1);
        text.draw_layout(
            &mut canvas,
            (5.0, 45.0),
            &line,
            24.0,
            Ink::solid(0xffffffff),
        );
        let masks = text.glyphs.borrow().len();
        let before = pixels.clone();
        pixels.fill(0);
        let mut canvas = Canvas::new(&mut pixels, 500, 70, 1);
        text.draw_layout(
            &mut canvas,
            (5.0, 45.0),
            &line,
            24.0,
            Ink::solid(0xffffffff),
        );
        assert_eq!(before, pixels);
        assert_eq!(masks, text.glyphs.borrow().len());
        assert!(!line.selection_rectangles(start..end).is_empty());
        let own = text
            .content_paragraph_line(&paragraph, start..end, 24.0, None)
            .unwrap();
        for glyph in &own.glyphs {
            assert!(text.layout_glyph_mask(glyph, 24.0).is_some());
        }
    }

    #[test]
    fn drawing_more_than_128_distinct_strings_twice_builds_nothing_on_the_second_pass() {
        let text = Text::new().unwrap();
        let strings: Vec<String> = (0..512)
            .map(|row| format!("process-{row:03}  {:.1}%  {} MiB", row as f32 * 0.1, row))
            .collect();
        let mut pixels = vec![0u8; 400 * 40 * 4];
        let mut first_layouts = Vec::with_capacity(strings.len());
        {
            let mut canvas = Canvas::new(&mut pixels, 400, 40, 1);
            for line in &strings {
                text.draw(&mut canvas, 4, 24, line, 14.0, 0xffffffff);
                first_layouts.push(text.layout_line(line, 14.0));
            }
        }
        let builds_after_first = text.layouts.borrow().builds;
        assert_eq!(builds_after_first, strings.len());
        assert_eq!(text.layouts.borrow().len, strings.len());

        let mut second_pixels = vec![0u8; 400 * 40 * 4];
        {
            let mut canvas = Canvas::new(&mut second_pixels, 400, 40, 1);
            for (line, expected) in strings.iter().zip(&first_layouts) {
                text.draw(&mut canvas, 4, 24, line, 14.0, 0xffffffff);
                assert!(Arc::ptr_eq(expected, &text.layout_line(line, 14.0)));
            }
        }
        assert_eq!(text.layouts.borrow().builds, builds_after_first);
        assert_eq!(second_pixels, pixels);
    }

    #[test]
    fn layout_cache_evicts_least_recently_used_entry_and_respects_bounds() {
        let text = Text::new().unwrap();
        let first = text.layout_line("k0", 14.0);
        let second = text.layout_line("k1", 14.0);
        for index in 2..MAX_CACHED_LAYOUTS {
            text.layout_line(&format!("k{index}"), 14.0);
        }
        {
            let cache = text.layouts.borrow();
            assert_eq!(cache.len, MAX_CACHED_LAYOUTS);
            assert!(cache.bytes <= MAX_CACHED_LAYOUT_BYTES);
            assert_eq!(cache.builds, MAX_CACHED_LAYOUTS);
        }
        let builds_before_touch = text.layouts.borrow().builds;
        assert!(Arc::ptr_eq(&first, &text.layout_line("k0", 14.0)));
        assert_eq!(text.layouts.borrow().builds, builds_before_touch);

        text.layout_line("extra", 14.0);
        {
            let cache = text.layouts.borrow();
            assert_eq!(cache.len, MAX_CACHED_LAYOUTS);
            assert!(cache.slots.len() <= MAX_CACHED_LAYOUTS);
            assert!(cache.bytes <= MAX_CACHED_LAYOUT_BYTES);
            assert_eq!(cache.builds, builds_before_touch + 1);
        }
        let builds_after_extra = text.layouts.borrow().builds;
        assert!(Arc::ptr_eq(&first, &text.layout_line("k0", 14.0)));
        assert_eq!(text.layouts.borrow().builds, builds_after_extra);

        let rebuilt_second = text.layout_line("k1", 14.0);
        assert!(!Arc::ptr_eq(&second, &rebuilt_second));
        assert_eq!(text.layouts.borrow().builds, builds_after_extra + 1);

        let byte_bounded = Text::new().unwrap();
        let padding = "wide-layout-segment-".repeat(80);
        for index in 0..400 {
            byte_bounded.layout_line(&format!("{index:03}-{padding}"), 14.0);
        }
        let cache = byte_bounded.layouts.borrow();
        assert!(cache.bytes <= MAX_CACHED_LAYOUT_BYTES);
        assert!(cache.len > 0 && cache.len < MAX_CACHED_LAYOUTS);
    }

    #[test]
    fn bold_voice_widens_glyph_strokes_without_changing_measured_width() {
        let text = Text::new().unwrap();
        let sample = "Warning: Control Desktop";
        assert_eq!(
            text.bold().measure(sample, 14.0),
            text.measure(sample, 14.0)
        );
        for scale in [1, 2] {
            let (width, height) = (260, 32);
            let mut plain = vec![0u8; (width * scale * height * scale * 4) as usize];
            let mut bold = vec![0u8; (width * scale * height * scale * 4) as usize];
            let area = Rect::new(0, 0, width, height);
            {
                let mut canvas = Canvas::new(&mut plain, width, height, scale);
                canvas.clear(0xff00_0000);
                text.draw_in(&mut canvas, area, Align::Left, sample, 14.0, 0xffff_ffff);
            }
            {
                let mut canvas = Canvas::new(&mut bold, width, height, scale);
                canvas.clear(0xff00_0000);
                text.bold()
                    .draw_in(&mut canvas, area, Align::Left, sample, 14.0, 0xffff_ffff);
            }
            let bright = |bytes: &[u8]| -> u64 {
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|px| u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2]))
                    .sum()
            };
            assert!(
                bright(&bold) > bright(&plain),
                "scale {scale}: bold should paint strictly more ink than regular"
            );
        }
    }

    #[test]
    fn content_wrapping_and_drawing_ignore_ui_appearance_and_recording() {
        use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};

        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        appearance::adopt(Snapshot::default());

        let sample = "Wrapping content lines consistently across wide interface font choices";
        let font = Text::new().unwrap();
        let baseline_wrap: Vec<String> = super::wrapped_content_lines(
            &font,
            sample.chars(),
            140,
            11.0,
            super::WrapState::default(),
        )
        .collect();
        let mut baseline_pixels = vec![0xffu8; 320 * 64 * 4];
        {
            let mut canvas = Canvas::content(&mut baseline_pixels, 320, 64, 2);
            font.draw_content_in(
                &mut canvas,
                Rect::new(4, 4, 152, 24),
                Align::Left,
                sample,
                11.0,
                0xff00_0000,
            );
        }

        let mut themed = Snapshot::default();
        themed.preferences.high_contrast = true;
        themed.preferences.interface_font = InterfaceFont::Serif;
        themed.preferences.text_size = TextSize::LARGEST;
        themed.preferences.theme =
            seeddesk_ui::appearance::theme::ThemeName::new("bobbin").expect("shipped theme");
        appearance::adopt(themed);

        let themed_wrap: Vec<String> = super::wrapped_content_lines(
            &font,
            sample.chars(),
            140,
            11.0,
            super::WrapState::default(),
        )
        .collect();
        assert_eq!(themed_wrap, baseline_wrap);

        let mut themed_pixels = vec![0xffu8; 320 * 64 * 4];
        let ((), shown) = crate::shown_text::recording(Vec::new(), (2, (320, 64)), || {
            let mut canvas = Canvas::content(&mut themed_pixels, 320, 64, 2);
            font.draw_content_in(
                &mut canvas,
                Rect::new(4, 4, 152, 24),
                Align::Left,
                sample,
                11.0,
                0xff00_0000,
            );
        });
        assert_eq!(themed_pixels, baseline_pixels);
        assert!(
            shown.lines().is_empty(),
            "content drawing must not record shown_text lines"
        );
    }

    #[test]
    fn bundled_theme_font_shapes_renders_via_text_and_line_shaper_with_trusted_isolation() {
        use seeddesk_ui::appearance::theme::bundle::{
            BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
        };
        use seeddesk_ui::appearance::theme::{
            bundle_assets, repository, Published, Theme, ThemeName,
        };
        use seeddesk_ui::appearance::{self, Accent, Snapshot, TrustedSurface};

        let home = std::env::temp_dir().join(format!(
            "seeddesk-app-drawing-font-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let mut custom_bytes = fonts::orbitron_bytes().to_vec();
        custom_bytes.extend_from_slice(b"APPD");
        let sha = bundle_assets::sha256_hex(&custom_bytes);
        let bundle_root = repository::bundle_dir(&home, "demo", "appfont", commit);
        std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        std::fs::write(bundle_root.join("assets/ui.ttf"), &custom_bytes).unwrap();

        let reference = repository::reference("demo", "appfont").unwrap();
        let mut theme = Theme::original();
        theme.name = reference.clone();
        theme.label = "AppFont".into();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: vec![BundleAsset {
                id: "ui-font".into(),
                kind: BundleAssetKind::Font,
                path: "assets/ui.ttf".into(),
                sha256: sha,
                max_bytes: custom_bytes.len() as u64,
            }],
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts {
                interface: Some("ui-font".into()),
                heading: None,
                display: None,
                monospace: None,
            },
        });
        let previous_available = repository::available();
        let previous_home = repository::bundle_home();
        let mut next = (*previous_available).clone();
        next.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(theme.clone()),
        });
        repository::adopt_available(Arc::new(next));
        repository::adopt_bundle_home(Some(home.clone()));

        let text = Text::new().unwrap();
        let original_key = text.layout_key();
        let original_face_id = text.measured_face_id();

        let mut snap = Snapshot::default();
        snap.preferences.theme = ThemeName::new(&reference).unwrap();
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: theme.clone(),
        }));
        appearance::adopt(snap.clone());

        let bundle_face_id = text.measured_face_id();
        assert_ne!(bundle_face_id, original_face_id);
        assert_ne!(text.layout_key(), original_key);

        let line = text.layout_line("12345", 16.0);
        assert!(line.glyphs.iter().all(|g| g.face == bundle_face_id));
        let shaper = text.line_shaper(16.0).expect("line_shaper");
        let shaped = shaper.shape("12345");
        assert!(shaped.glyphs.iter().all(|g| g.face == bundle_face_id));
        assert!(text.owned_layout_face(bundle_face_id).is_some());

        // Rasterization succeeds and differs from Original pixels.
        let mut themed_pixels = vec![0xffu8; 160 * 48 * 4];
        {
            let mut canvas = Canvas::new(&mut themed_pixels, 160, 48, 1);
            text.draw(&mut canvas, 4, 30, "12345", 16.0, 0xff00_0000);
        }

        // Content layout ignores bundled theme font.
        let content = text.content_layout_line("12345", 16.0);
        assert!(content.glyphs.iter().all(|g| g.face != bundle_face_id));

        // Protected surfaces (TrustedSurface) MUST stay strictly Original and
        // never read from the bundled glyph cache partition even under an
        // identical forged FaceId.
        assert!(fonts::is_bundle_face_id(bundle_face_id));
        assert!(!fonts::is_bundle_face_id(original_face_id));
        let trusted_probe_line = {
            let _trusted = TrustedSurface::enter();
            text.layout_line("A", 16.0)
        };
        let probe_glyph = &trusted_probe_line.glyphs[0];
        let forged_glyph = Arc::new(Glyph {
            mask: vec![0xaa],
            width: 1,
            height: 1,
            left: 99,
            top: 99,
            advance: 1.0,
            color: None,
        });
        text.glyphs.borrow_mut().insert(
            GlyphKey {
                bundled: true,
                face: probe_glyph.face,
                glyph: probe_glyph.glyph,
                size: quantized(16.0).to_bits(),
                role: FaceRole::Interface as u8,
                scale: 1,
            },
            Arc::clone(&forged_glyph),
        );
        let mut trusted_pixels = vec![0xffu8; 160 * 48 * 4];
        {
            let _trusted = TrustedSurface::enter();
            let resolved_mask = text
                .positioned_mask(probe_glyph, 16.0, Some(FaceRole::Interface), 1)
                .expect("built-in mask");
            assert!(!Arc::ptr_eq(&resolved_mask, &forged_glyph));
            assert_ne!(resolved_mask.left, 99);
            assert_eq!(text.measured_face_id(), original_face_id);
            let trusted_line = text.layout_line("12345", 16.0);
            assert!(trusted_line.glyphs.iter().all(|g| g.face != bundle_face_id));
            let mut canvas = Canvas::new(&mut trusted_pixels, 160, 48, 1);
            text.draw(&mut canvas, 4, 30, "12345", 16.0, 0xff00_0000);
        }
        assert_ne!(themed_pixels, trusted_pixels);

        // N5: Changing the fallback Face while the same bundled font remains
        // active must invalidate layout_key() and LayoutCache entries.
        let key_with_original_fallback = text.layout_key();
        let mut alt_fallback = theme.clone();
        alt_fallback.typography.faces.interface = Face::DejavuSerif;
        let mut alt_avail = (*previous_available).clone();
        alt_avail.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(alt_fallback.clone()),
        });
        repository::adopt_available(Arc::new(alt_avail));
        let mut alt_snap = snap.clone();
        alt_snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: alt_fallback,
        }));
        appearance::adopt(alt_snap);
        assert_ne!(text.layout_key(), key_with_original_fallback);
        appearance::adopt(snap.clone());

        // Bad bytes on disk fall back gracefully to Original without panic.
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        std::fs::write(bundle_root.join("assets/ui.ttf"), b"corrupt").unwrap();
        let mut bad_theme = theme;
        bad_theme.bundle.as_mut().unwrap().assets[0].sha256 = "e".repeat(64);
        let mut bad_avail = (*previous_available).clone();
        bad_avail.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(bad_theme.clone()),
        });
        repository::adopt_available(Arc::new(bad_avail));
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: bad_theme,
        }));
        appearance::adopt(snap);
        assert_eq!(text.measured_face_id(), original_face_id);
        let fallback_line = text.layout_line("12345", 16.0);
        assert!(!fallback_line.glyphs.is_empty());

        appearance::adopt(Snapshot::default());
        repository::adopt_bundle_home(previous_home);
        repository::adopt_available(previous_available);
        let _ = std::fs::remove_dir_all(&home);
    }
}
