use super::*;
use harfrust::{Buffer, ClusterLevel};
use skrifa::{
    instance::{LocationRef, Size},
    MetadataProvider,
};
use std::sync::{Arc, OnceLock};
use unicode_bidi::{BidiInfo, Level};
use unicode_script::{Script, UnicodeScript};

struct SharedFontBytes(Arc<[u8]>);

impl AsRef<[u8]> for SharedFontBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// A parsed OpenType face borrowing its actual source bytes. Parsing indexes
/// tables, never expands outlines. The identity must distinguish bytes, face
/// index and variation instance; painters use it with the resulting glyph id.
#[derive(Clone)]
pub struct FontFace<'a> {
    pub id: FaceId,
    pub face: skrifa::FontRef<'a>,
    bytes: &'a [u8],
    owned_bytes: Option<Arc<[u8]>>,
    index: u32,
    charmap: skrifa::charmap::Charmap<'a>,
    shaping_font: Arc<OnceLock<Option<harfrust::Font>>>,
    units_per_em: u16,
}
impl<'a> FontFace<'a> {
    pub fn from_bytes(id: FaceId, bytes: &'a [u8], index: u32) -> Option<Self> {
        let face = skrifa::FontRef::from_index(bytes, index).ok()?;
        let units_per_em = face
            .metrics(Size::unscaled(), LocationRef::default())
            .units_per_em;
        if units_per_em == 0 {
            return None;
        }
        let charmap = face.charmap();
        Some(Self {
            id,
            face,
            bytes,
            owned_bytes: None,
            index,
            charmap,
            shaping_font: Arc::new(OnceLock::new()),
            units_per_em,
        })
    }

    fn shaping_font(&self) -> Option<&harfrust::Font> {
        self.shaping_font
            .get_or_init(|| {
                count_metadata_build();
                let blob = match &self.owned_bytes {
                    Some(shared) => {
                        let shared: Arc<dyn AsRef<[u8]> + Send + Sync> =
                            Arc::new(SharedFontBytes(Arc::clone(shared)));
                        harfrust::font::Blob::from(shared)
                    }
                    None => harfrust::font::Blob::from(self.bytes.to_vec()),
                };
                harfrust::Font::new(blob, self.index)
            })
            .as_ref()
    }

    pub fn units_per_em(&self) -> u16 {
        self.units_per_em
    }
    /// Whether this face exposes at least one character-to-glyph mapping.
    pub fn has_charmap(&self) -> bool {
        self.charmap.mappings().next().is_some()
    }
    pub fn glyph_index(&self, character: char) -> Option<u16> {
        u16::try_from(self.charmap.map(character)?.to_u32())
            .ok()
            .filter(|g| *g != 0)
    }
    pub fn line_metrics(&self, size: f32) -> Option<LineMetrics> {
        if !size.is_finite() || size <= 0.0 {
            return None;
        }
        let m = self.face.metrics(Size::new(size), LocationRef::default());
        if !m.ascent.is_finite()
            || !m.descent.is_finite()
            || !m.leading.is_finite()
            || !(m.ascent - m.descent + m.leading).is_finite()
        {
            return None;
        }
        Some(LineMetrics {
            ascent: m.ascent,
            descent: m.descent,
            line_gap: m.leading,
        })
    }
    pub fn glyph_metrics(&self, glyph: u16, size: f32) -> Option<GlyphMetrics> {
        if !size.is_finite() || size <= 0.0 {
            return None;
        }
        let metrics = self
            .face
            .glyph_metrics(Size::new(size), LocationRef::default());
        let id = skrifa::GlyphId::new(u32::from(glyph));
        let advance = metrics.advance_width(id)?;
        if !advance.is_finite() {
            return None;
        }
        // A colour glyph's ink is its picture, whose outline may be empty.
        if let Some((left, top, right, bottom)) = super::color::color_box(self, glyph, size) {
            return Some(GlyphMetrics {
                left: left as i32,
                top: top as i32,
                width: (right - left) as i32,
                height: (bottom - top) as i32,
                advance,
            });
        }
        let Some(bounds) = metrics.bounds(id) else {
            return Some(GlyphMetrics {
                advance,
                ..GlyphMetrics::default()
            });
        };
        let left = bounds.x_min.floor();
        let top = (-bounds.y_max).floor();
        let width = bounds.x_max.ceil() - left;
        let height = (-bounds.y_min).ceil() - top;
        if [left, top, width, height]
            .iter()
            .any(|v| !v.is_finite() || *v < i32::MIN as f32 || *v >= i32::MAX as f32)
        {
            return None;
        }
        Some(GlyphMetrics {
            left: left as i32,
            top: top as i32,
            width: width as i32,
            height: height as i32,
            advance,
        })
    }
    pub fn covers(&self, text: &str) -> bool {
        text.chars()
            .all(|c| ignorable(c) || self.charmap.map(c).is_some_and(|g| g.to_u32() != 0))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlyphMetrics {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub advance: f32,
}
/// Unhinted logical font metrics. Descent follows the font convention and is
/// negative below the baseline; LineLayout stores its positive magnitude.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
}

#[derive(Clone)]
enum OwnedFontBytes {
    Static(&'static [u8]),
    Shared(Arc<[u8]>),
}

impl OwnedFontBytes {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(bytes) => bytes,
            Self::Shared(bytes) => bytes,
        }
    }
}

/// An immutable owned face with reusable shaping metadata. The bytes and
/// collection index bind the cache for its entire lifetime, so a face view
/// cannot accidentally reuse another font's metadata or require self-borrowing.
#[derive(Clone)]
pub struct OwnedFace {
    bytes: OwnedFontBytes,
    index: u32,
    id: FaceId,
    shaping_font: Arc<OnceLock<Option<harfrust::Font>>>,
    units_per_em: u16,
}
impl OwnedFace {
    pub fn new(bytes: Arc<[u8]>, index: u32) -> Option<Self> {
        let id = super::fonts::identity(&bytes, index);
        Self::new_with_id(id, bytes, index)
    }
    /// Constructs an owned face bound to an explicit caller-computed [`FaceId`]
    /// (for example, a domain-separated SHA-256 bundled theme face identity).
    pub fn new_with_id(id: FaceId, bytes: Arc<[u8]>, index: u32) -> Option<Self> {
        let face = FontFace::from_bytes(id, &bytes, index)?;
        let (shaping_font, units_per_em) = (face.shaping_font.clone(), face.units_per_em);
        Some(Self {
            bytes: OwnedFontBytes::Shared(bytes),
            index,
            id,
            shaping_font,
            units_per_em,
        })
    }
    /// Constructs a static-backed owned face bound to an explicit [`FaceId`]
    /// without copying the compiled-in font bytes.
    pub fn from_static_bytes(id: FaceId, bytes: &'static [u8], index: u32) -> Option<Self> {
        let face = FontFace::from_bytes(id, bytes, index)?;
        Some(Self::from_static_face(&face))
    }
    /// Wraps a compiled-in static `FontFace<'static>` without copying its font
    /// bytes or rebuilding its `harfrust::Font` shaping cache.
    pub fn from_static_face(face: &FontFace<'static>) -> Self {
        Self {
            bytes: OwnedFontBytes::Static(face.bytes),
            index: face.index,
            id: face.id,
            shaping_font: Arc::clone(&face.shaping_font),
            units_per_em: face.units_per_em,
        }
    }
    pub fn id(&self) -> FaceId {
        self.id
    }
    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }
    pub fn units_per_em(&self) -> u16 {
        self.units_per_em
    }
    pub fn face(&self) -> Option<FontFace<'_>> {
        let bytes = self.bytes.as_slice();
        let face = skrifa::FontRef::from_index(bytes, self.index).ok()?;
        let charmap = face.charmap();
        let owned_bytes = match &self.bytes {
            OwnedFontBytes::Static(_) => None,
            OwnedFontBytes::Shared(shared) => Some(Arc::clone(shared)),
        };
        Some(FontFace {
            id: self.id,
            face,
            bytes,
            owned_bytes,
            index: self.index,
            charmap,
            shaping_font: self.shaping_font.clone(),
            units_per_em: self.units_per_em,
        })
    }
    pub fn glyph_index(&self, character: char) -> Option<u16> {
        self.face()?.glyph_index(character)
    }
    pub fn line_metrics(&self, size: f32) -> Option<LineMetrics> {
        self.face()?.line_metrics(size)
    }
    pub fn glyph_metrics(&self, glyph: u16, size: f32) -> Option<GlyphMetrics> {
        self.face()?.glyph_metrics(glyph, size)
    }
    pub fn family_name(&self) -> Option<String> {
        font_family_name(self.bytes.as_slice(), self.index)
    }
}

fn is_forbidden_family_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            ',' | ':'
                | ';'
                | '='
                | '/'
                | '\\'
                | '\''
                | '"'
                | '\u{00AD}' // soft hyphen
                | '\u{034F}' // combining grapheme joiner
                | '\u{061C}' // Arabic letter mark
                | '\u{115F}'..='\u{1160}' // Hangul Choseong/Jungseong fillers
                | '\u{180B}'..='\u{180F}' // Mongolian free variation selectors & vowel separator
                | '\u{200B}'..='\u{200F}' // zero-width space/joiners, LRM/RLM
                | '\u{202A}'..='\u{202E}' // bidi embeddings & overrides
                | '\u{2060}'..='\u{2069}' // word joiner, invisible ops, bidi isolates
                | '\u{3164}' // Hangul filler
                | '\u{FE00}'..='\u{FE0F}' // variation selectors
                | '\u{FEFF}' // BOM / ZWNBSP
                | '\u{FFA0}' // halfwidth Hangul filler
                | '\u{FFFC}'..='\u{FFFF}' // object replacement & specials
                | '\u{E0020}'..='\u{E007F}' // Unicode tag characters
                | '\u{E0100}'..='\u{E01EF}' // variation selectors supplement
        )
        || (c.is_whitespace() && c != ' ')
}

fn is_reserved_fontconfig_family(clean: &str) -> bool {
    // Fontconfig ignores spaces and uses full Unicode case folding (e.g.
    // U+017F -> "s", U+FB01 -> "fi"; hyphens/underscores are also collapsed
    // here) when matching family aliases, so `"Mono space"`, `"Deja Vu Sans"`,
    // `"NotoSans"`, `"mono\u{017F}pace"`, and `"\u{FB01}xed"` must all be
    // normalized to one compact folded token before checking reserved names.
    let mut compact = String::with_capacity(clean.len());
    for ch in clean.chars() {
        if matches!(ch, ' ' | '-' | '_') {
            continue;
        }
        for lower in ch.to_uppercase().flat_map(char::to_lowercase) {
            compact.push(lower);
        }
    }
    const EXACT: &[&str] = &[
        "sans",
        "sansserif",
        "serif",
        "monospace",
        "mono",
        "systemui",
        "uisansserif",
        "uiserif",
        "uimonospace",
        "uirounded",
        "cursive",
        "fantasy",
        "emoji",
        "math",
        "fangsong",
        "fixed",
        "terminal",
    ];
    if EXACT.contains(&compact.as_str()) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "dejavu",
        "noto",
        "orbitron",
        "spacegrotesk",
        "cabin",
        "jetbrainsmono",
        "liberation",
    ];
    PREFIXES.iter().any(|prefix| compact.starts_with(prefix))
}

/// Validates and trims an extracted OpenType font family name for safe
/// fontconfig / Pango / XSETTINGS publication, refusing control, bidi-override,
/// zero-width, variation-selector, non-ASCII whitespace, font-description
/// metacharacters, and built-in or generic fontconfig family names (after
/// fontconfig-equivalent space/hyphen/underscore stripping) so bundled theme
/// fonts cannot shadow or spoof system faces.
#[must_use]
pub fn sanitize_font_family_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    if trimmed.chars().any(is_forbidden_family_char) {
        return None;
    }
    if !trimmed.chars().any(char::is_alphabetic) {
        return None;
    }
    if is_reserved_fontconfig_family(trimmed) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn font_face_count(bytes: &[u8]) -> Option<u32> {
    const MAX_COLLECTION_FACES: u32 = 64;
    if bytes.get(0..4) == Some(b"ttcf") {
        let count = u32::from_be_bytes(bytes.get(8..12)?.try_into().ok()?);
        if count == 0 || count > MAX_COLLECTION_FACES {
            return None;
        }
        Some(count)
    } else {
        Some(1)
    }
}

/// Extracts and sanitizes the OpenType family name for `index` (preferring
/// typographic family name ID 16, falling back to legacy family name ID 1,
/// English entry preferred) from raw SFNT/TTC font bytes.
///
/// Inspects **every** face in the font/collection and **every** family-name
/// record (`ID 1` Family, `ID 16` Typographic Family, `ID 21` WWS Family); if
/// **any** family record in **any** face is reserved or contains forbidden
/// characters, the entire font is refused (`None`) so a font cannot smuggle a
/// spoofed system family beside a benign one.
#[must_use]
pub fn font_family_name(bytes: &[u8], index: u32) -> Option<String> {
    use skrifa::raw::TableProvider as _;

    let face_count = font_face_count(bytes)?;
    if index >= face_count {
        return None;
    }
    const ALL_FAMILY_IDS: [skrifa::string::StringId; 3] = [
        skrifa::string::StringId::TYPOGRAPHIC_FAMILY_NAME,
        skrifa::string::StringId::FAMILY_NAME,
        skrifa::string::StringId::WWS_FAMILY_NAME,
    ];
    let mut chosen_en: [Option<String>; 2] = [None, None];
    let mut chosen_any: [Option<String>; 2] = [None, None];
    for face_idx in 0..face_count {
        let face = skrifa::FontRef::from_index(bytes, face_idx).ok()?;
        // Inspect raw `name` records first so an undecodable/exotic platform
        // encoding on ID 1, 16, or 21 cannot bypass `localized_strings`.
        let name_table = face.name().ok()?;
        let string_data = name_table.string_data();
        for record in name_table.name_record() {
            if ALL_FAMILY_IDS.contains(&record.name_id()) {
                let raw_text: String = record.string(string_data).ok()?.chars().collect();
                let _ = sanitize_font_family_name(&raw_text)?;
            }
        }
        for (slot, id) in ALL_FAMILY_IDS.iter().copied().enumerate() {
            for entry in face.localized_strings(id) {
                let text: String = entry.chars().collect();
                // Any reserved or forbidden family record in any face refuses the whole font.
                let clean = sanitize_font_family_name(&text)?;
                if face_idx == index && slot < 2 {
                    let is_en = entry
                        .language()
                        .is_some_and(|lang| lang == "en" || lang.starts_with("en-"));
                    if is_en && chosen_en[slot].is_none() {
                        chosen_en[slot] = Some(clean);
                    } else if chosen_any[slot].is_none() {
                        chosen_any[slot] = Some(clean);
                    }
                }
            }
        }
    }
    chosen_en[0]
        .take()
        .or_else(|| chosen_any[0].take())
        .or_else(|| chosen_en[1].take())
        .or_else(|| chosen_any[1].take())
}
fn ignorable(c: char) -> bool {
    matches!(c, '\u{200c}'|'\u{200d}'|'\u{fe00}'..='\u{fe0f}'|'\u{e0100}'..='\u{e01ef}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{061c}'|'\u{200e}'|'\u{200f}')
}
/// The face a grapheme is set in: the first that covers it, except that a
/// grapheme presented as emoji takes the colour emoji face whenever it covers
/// it, ahead of a text face that also has a plain outline for it.
fn resolve_face(faces: &[FontFace<'_>], grapheme: &str) -> usize {
    if super::emoji::presented_as_emoji(grapheme) {
        if let Some(index) = faces
            .iter()
            .position(|f| f.id == super::fonts::EMOJI && f.covers(grapheme))
        {
            return index;
        }
    }
    faces.iter().position(|f| f.covers(grapheme)).unwrap_or(0)
}
#[derive(Clone)]
struct Span {
    source: Range<usize>,
    face: usize,
    script: Script,
    level: Level,
}

/// Shape a line with whole-grapheme fallback (colour emoji prioritized, .notdef on first face),
/// preserving source bytes.
/// Invalid sizes yield empty layout; empty faces yield zero-width stops; bidi/script never cross
/// paragraph breaks.
pub fn shape_line<'l>(
    text: &str,
    faces: &[FontFace<'_>],
    size: f32,
    direction: Direction,
    language: impl Into<Language<'l>>,
) -> LineLayout {
    shape_text(text, faces, size, direction, language.into(), None)
}

/// [`shape_line`] with the language kana or Hangul in the whole source
/// implies, once found, kept for every logical paragraph inside it.
fn shape_text(
    text: &str,
    faces: &[FontFace<'_>],
    size: f32,
    direction: Direction,
    language: Language<'_>,
    implied: Option<Option<&'static str>>,
) -> LineLayout {
    let mut result = LineLayout {
        source_len: text.len(),
        ..LineLayout::default()
    };
    if !size.is_finite() || size <= 0.0 {
        result.rebuild_carets();
        return result;
    }
    let bidi = BidiInfo::new(text, base_level(direction));
    if bidi.paragraphs.len() > 1 {
        let implied = implied.unwrap_or_else(|| implied_language(text));
        for paragraph in &bidi.paragraphs {
            let part = shape_text(
                &text[paragraph.range.clone()],
                faces,
                size,
                direction,
                language,
                Some(implied),
            );
            let offset = result.width;
            result.ascent = result.ascent.max(part.ascent);
            result.descent = result.descent.max(part.descent);
            result.width += part.width;
            result
                .glyphs
                .extend(part.glyphs.into_iter().map(|mut glyph| {
                    glyph.x += offset;
                    glyph.source.start += paragraph.range.start;
                    glyph.source.end += paragraph.range.start;
                    glyph
                }));
            result
                .clusters
                .extend(part.clusters.into_iter().map(|mut cluster| {
                    cluster.x += offset;
                    cluster.source.start += paragraph.range.start;
                    cluster.source.end += paragraph.range.start;
                    cluster
                }));
        }
        if !finite_geometry(&result) {
            result = LineLayout {
                source_len: text.len(),
                ..LineLayout::default()
            };
        }
        result.rebuild_carets();
        return result;
    }
    let mut levels = bidi.levels.clone();
    for p in &bidi.paragraphs {
        let reordered = bidi.reordered_levels(p, p.range.clone());
        levels[p.range.clone()].copy_from_slice(&reordered[p.range.clone()]);
    }
    let boundaries = grapheme_boundaries(text);
    let scripts = scripts_for(text, &boundaries, &levels);
    let implied = implied.unwrap_or_else(|| implied_by(&scripts));
    shape_resolved(
        ResolvedLine {
            text,
            boundaries: &boundaries,
            scripts: &scripts,
            levels: &levels,
            origin: 0,
        },
        faces,
        size,
        Resolved { language, implied },
    )
}

/// The language a text shows through its own letters: Japanese when it holds
/// kana, Korean when it holds Hangul, whichever comes first.
pub fn implied_language(text: &str) -> Option<&'static str> {
    text.chars().find_map(|c| implied_by_script(c.script()))
}
fn implied_by(scripts: &[Script]) -> Option<&'static str> {
    scripts.iter().find_map(|s| implied_by_script(*s))
}
fn implied_by_script(script: Script) -> Option<&'static str> {
    match script {
        Script::Hiragana | Script::Katakana => Some("ja"),
        Script::Hangul => Some("ko"),
        _ => None,
    }
}
/// The runs whose forms differ by region: Chinese characters and the scripts
/// written beside them, including punctuation that takes their script.
fn east_asian(script: Script) -> bool {
    matches!(
        script,
        Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul | Script::Bopomofo
    )
}
#[derive(Clone, Copy)]
struct Resolved<'a> {
    language: Language<'a>,
    implied: Option<&'static str>,
}
impl Resolved<'_> {
    fn for_script(&self, script: Script) -> Option<&str> {
        self.language.declared.or_else(|| {
            east_asian(script)
                .then(|| self.implied.or(self.language.preferred_han))
                .flatten()
        })
    }
}

fn scripts_for(text: &str, boundaries: &[usize], levels: &[Level]) -> Vec<Script> {
    let mut scripts: Vec<_> = boundaries
        .windows(2)
        .map(|r| {
            text[r[0]..r[1]]
                .chars()
                .map(|c| c.script())
                .find(|s| !matches!(s, Script::Common | Script::Inherited | Script::Unknown))
                .unwrap_or(Script::Common)
        })
        .collect();
    let mut previous = Script::Common;
    let mut level = Level::ltr();
    for (i, script) in scripts.iter_mut().enumerate() {
        let current = levels.get(boundaries[i]).copied().unwrap_or(Level::ltr());
        if current != level {
            previous = Script::Common;
            level = current;
        }
        if *script == Script::Common {
            *script = previous;
        } else {
            previous = *script;
        }
    }
    previous = Script::Common;
    for (i, script) in scripts.iter_mut().enumerate().rev() {
        let current = levels.get(boundaries[i]).copied().unwrap_or(Level::ltr());
        if current != level {
            previous = Script::Common;
            level = current;
        }
        if *script == Script::Common {
            *script = previous;
        } else {
            previous = *script;
        }
    }
    scripts
}

/// Immutable original source and paragraph bidi/script analysis. Build once
/// when source or direction changes; shape finalized rows without analyzing
/// preceding source again. The owner retains returned layouts for paint/hit.
pub struct Paragraph {
    text: Arc<str>,
    classes: Vec<unicode_bidi::BidiClass>,
    levels: Vec<Level>,
    paragraphs: Vec<unicode_bidi::ParagraphInfo>,
    boundaries: Vec<usize>,
    scripts: Vec<Script>,
    /// What kana or Hangul anywhere in the source implies for all of it.
    implied: Option<&'static str>,
}
impl Paragraph {
    pub fn new(text: Arc<str>, direction: Direction) -> Self {
        let bidi = BidiInfo::new(&text, base_level(direction));
        let boundaries = grapheme_boundaries(&text);
        let scripts = scripts_for(&text, &boundaries, &bidi.levels);
        let (classes, levels, paragraphs) = (bidi.original_classes, bidi.levels, bidi.paragraphs);
        let implied = implied_by(&scripts);
        Self {
            text,
            classes,
            levels,
            paragraphs,
            boundaries,
            scripts,
            implied,
        }
    }
    /// Source plus retained analysis allocation capacities; includes the shared
    /// Arc source once and excludes fonts and separately retained row layouts.
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.text.len()
            + self.classes.capacity() * std::mem::size_of::<unicode_bidi::BidiClass>()
            + self.levels.capacity() * std::mem::size_of::<Level>()
            + self.paragraphs.capacity() * std::mem::size_of::<unicode_bidi::ParagraphInfo>()
            + self.boundaries.capacity() * std::mem::size_of::<usize>()
            + self.scripts.capacity() * std::mem::size_of::<Script>()
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    /// Wrap rows passing absolute offsets to measure while keeping paragraph bidi/isolate context
    /// across all rows.
    /// Excludes hard separators (CRLF as one break) and retains empty and trailing rows in source
    /// bytes.
    pub fn wrap_ranges(
        &self,
        width: f32,
        measure: impl FnMut(Range<usize>) -> f32,
    ) -> Vec<Range<usize>> {
        super::wrap_ranges_at(&self.text, width, measure)
    }
    pub fn grapheme_boundaries(&self) -> &[usize] {
        &self.boundaries
    }
    /// Shape a grapheme-aligned single-paragraph row (row-local geometry, absolute source/caret
    /// offsets; None if invalid/cross-paragraph).
    /// Font/size/language stay independent of analysis direction; kana/Hangul anywhere in source
    /// implies language for every row.
    pub fn shape_range<'l>(
        &self,
        source: Range<usize>,
        faces: &[FontFace<'_>],
        size: f32,
        language: impl Into<Language<'l>>,
    ) -> Option<LineLayout> {
        let language = language.into();
        let lo = self.boundaries.binary_search(&source.start).ok()?;
        let hi = self.boundaries.binary_search(&source.end).ok()?;
        if lo > hi {
            return None;
        }
        let mut result = LineLayout {
            source_len: self.text.len(),
            ..LineLayout::default()
        };
        if lo == hi {
            result.rebuild_carets();
            result.carets[0].caret.byte = source.start;
            return Some(result);
        }
        let at = self
            .paragraphs
            .partition_point(|p| p.range.end <= source.start);
        let paragraph = self.paragraphs.get(at)?;
        if source.end > paragraph.range.end {
            return None;
        }
        // The component's public L1 API clones its complete level vector.
        // Present a row-sized view with already resolved paragraph levels so
        // all subsequent copying/work is proportional to this row, not source.
        count_row_bytes(source.len() * 3);
        let row = BidiInfo {
            text: &self.text[source.clone()],
            original_classes: self.classes[source.clone()].to_vec(),
            levels: self.levels[source.clone()].to_vec(),
            paragraphs: Vec::new(),
        };
        let info = unicode_bidi::ParagraphInfo {
            range: 0..source.len(),
            level: paragraph.level,
        };
        let levels = row.reordered_levels(&info, 0..source.len());
        Some(shape_resolved(
            ResolvedLine {
                text: &self.text,
                boundaries: &self.boundaries[lo..=hi],
                scripts: &self.scripts[lo..hi],
                levels: &levels,
                origin: source.start,
            },
            faces,
            size,
            Resolved {
                language,
                implied: self.implied,
            },
        ))
    }
}
fn base_level(direction: Direction) -> Option<Level> {
    match direction {
        Direction::Auto => None,
        Direction::LeftToRight => Some(Level::ltr()),
        Direction::RightToLeft => Some(Level::rtl()),
    }
}
struct ResolvedLine<'a> {
    text: &'a str,
    boundaries: &'a [usize],
    scripts: &'a [Script],
    levels: &'a [Level],
    origin: usize,
}
fn shape_resolved(
    line: ResolvedLine<'_>,
    faces: &[FontFace<'_>],
    size: f32,
    language: Resolved<'_>,
) -> LineLayout {
    let ResolvedLine {
        text,
        boundaries,
        scripts,
        levels,
        origin,
    } = line;
    let mut result = LineLayout {
        source_len: text.len(),
        ..LineLayout::default()
    };
    if !size.is_finite() || size <= 0.0 {
        result.rebuild_carets();
        result.carets[0].caret.byte = origin;
        return result;
    }
    // These cardinalities are known before shaping. Exact reservations avoid
    // geometric spare capacity dominating a large retained source row.
    result
        .clusters
        .reserve_exact(boundaries.len().saturating_sub(1));
    if !faces.is_empty() {
        let start = boundaries.first().copied().unwrap_or(origin);
        let end = boundaries.last().copied().unwrap_or(start);
        result
            .glyphs
            .reserve_exact(text[start..end].chars().count());
    }
    let items = boundaries.windows(2).zip(scripts).map(|(r, script)| Span {
        source: r[0]..r[1],
        face: resolve_face(faces, &text[r[0]..r[1]]),
        script: *script,
        level: levels.get(r[0] - origin).copied().unwrap_or(Level::ltr()),
    });
    let mut spans: Vec<Span> = Vec::new();
    for item in items {
        if let Some(last) = spans.last_mut() {
            if last.face == item.face && last.script == item.script && last.level == item.level {
                last.source.end = item.source.end;
                continue;
            }
        }
        spans.push(item);
    }
    let visual = BidiInfo::reorder_visual(&spans.iter().map(|s| s.level).collect::<Vec<_>>());
    for index in visual {
        let span = &spans[index];
        let Some(font) = faces.get(span.face) else {
            for range in boundary_slice(boundaries, span.source.clone()).windows(2) {
                result.clusters.push(Cluster {
                    source: range[0]..range[1],
                    x: result.width,
                    width: 0.0,
                    level: span.level.number(),
                });
            }
            continue;
        };
        let factor = size / font.units_per_em as f32;
        let metrics = font.face.metrics(Size::new(size), LocationRef::default());
        result.ascent = result.ascent.max(metrics.ascent);
        result.descent = result.descent.max(-metrics.descent);
        let mut buffer = Buffer::new();
        for pair in boundary_slice(boundaries, span.source.clone()).windows(2) {
            let cluster = u32::try_from(pair[0] - span.source.start).unwrap_or(u32::MAX);
            for character in text[pair[0]..pair[1]].chars() {
                buffer.push(character as u32, cluster);
            }
        }
        buffer.set_cluster_level(ClusterLevel::MonotoneGraphemes);
        buffer.set_direction(if span.level.is_rtl() {
            harfrust::Direction::RightToLeft
        } else {
            harfrust::Direction::LeftToRight
        });
        if let Ok(s) = span.script.short_name().parse() {
            buffer.set_script(Some(s));
        }
        if let Some(l) = language
            .for_script(span.script)
            .and_then(|l| l.parse().ok())
        {
            buffer.set_language(Some(l));
        }
        buffer.guess_segment_properties();
        if let Some(shaping_font) = font.shaping_font() {
            let shaper = harfrust::ShaperFont::new(shaping_font);
            let _ = harfrust::shape(&shaper, &mut buffer, harfrust::ShapeOptions::new());
        }
        let shaped = buffer;
        let mut starts = Vec::with_capacity(shaped.glyph_infos().len() + 1);
        starts.extend(
            shaped
                .glyph_infos()
                .iter()
                .map(|g| span.source.start + g.cluster as usize),
        );
        starts.push(span.source.end);
        starts.sort_unstable();
        starts.dedup();
        let mut group: Option<GlyphGroup> = None;
        for (info, pos) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            let start = span.source.start + info.cluster as usize;
            let end = starts
                .get(starts.partition_point(|b| *b <= start))
                .copied()
                .unwrap_or(span.source.end);
            let advance = pos.x_advance as f32 * factor;
            let glyph = u16::try_from(info.glyph_id).unwrap_or_default();
            result.glyphs.push(PositionedGlyph {
                face: font.id,
                glyph,
                source: start..end,
                x: result.width + pos.x_offset as f32 * factor,
                y: -(pos.y_offset as f32) * factor,
                advance,
            });
            if let Some(last) = group.as_mut().filter(|g| g.source.start == start) {
                last.width += advance;
                last.ligature = None;
            } else {
                if let Some(previous) = group.take() {
                    append_group_clusters(
                        &mut result.clusters,
                        previous,
                        boundaries,
                        span,
                        font,
                        factor,
                    );
                }
                group = Some(GlyphGroup {
                    source: start..end,
                    x: result.width,
                    width: advance,
                    ligature: Some((glyph, pos.x_offset as f32 * factor)),
                });
            }
            result.width += advance;
        }
        if let Some(group) = group {
            append_group_clusters(&mut result.clusters, group, boundaries, span, font, factor);
        }
    }
    // Source starts break visual-position ties, so no stable-sort scratch
    // buffer is needed to preserve the resulting order.
    result.clusters.sort_unstable_by(|a, b| {
        a.x.total_cmp(&b.x)
            .then_with(|| a.source.start.cmp(&b.source.start))
    });
    if !finite_geometry(&result) {
        result = LineLayout {
            source_len: text.len(),
            ..LineLayout::default()
        };
    }
    result.rebuild_carets();
    if result.clusters.is_empty() {
        result.carets[0].caret.byte = origin;
    }
    result
}

fn finite_geometry(line: &LineLayout) -> bool {
    line.width.is_finite()
        && line.ascent.is_finite()
        && line.descent.is_finite()
        && (line.ascent + line.descent).is_finite()
        && line
            .glyphs
            .iter()
            .all(|g| g.x.is_finite() && g.y.is_finite() && g.advance.is_finite())
        && line
            .clusters
            .iter()
            .all(|c| c.x.is_finite() && c.width.is_finite() && (c.x + c.width).is_finite())
}

struct GlyphGroup {
    source: Range<usize>,
    x: f32,
    width: f32,
    ligature: Option<(u16, f32)>,
}
fn append_group_clusters(
    clusters: &mut Vec<Cluster>,
    group: GlyphGroup,
    boundaries: &[usize],
    span: &Span,
    font: &FontFace<'_>,
    factor: f32,
) {
    let GlyphGroup {
        source,
        x,
        width,
        ligature,
    } = group;
    let points = boundary_slice(boundaries, source);
    let count = points.len().saturating_sub(1);
    let edges = ligature
        .and_then(|(glyph, offset)| ligature_edges(font, glyph, offset, factor, width, count));
    for (i, r) in points.windows(2).enumerate() {
        // Preserve the original coordinate-caret/equal-subdivision policy.
        let cell = width / count as f32;
        let visual = if span.level.is_rtl() {
            count - 1 - i
        } else {
            i
        };
        let (left, right) = edges
            .as_ref()
            .map_or((visual as f32 * cell, (visual + 1) as f32 * cell), |e| {
                (e[visual], e[visual + 1])
            });
        clusters.push(Cluster {
            source: r[0]..r[1],
            x: x + left,
            width: right - left,
            level: span.level.number(),
        });
    }
}
fn ligature_edges(
    font: &FontFace<'_>,
    glyph: u16,
    offset: f32,
    factor: f32,
    width: f32,
    count: usize,
) -> Option<Vec<f32>> {
    use skrifa::raw::{tables::gdef::CaretValue, TableProvider};
    if count < 2 {
        return None;
    }
    let list = font.face.gdef().ok()?.lig_caret_list()?.ok()?;
    let index = list
        .coverage()
        .ok()?
        .get(skrifa::GlyphId::new(u32::from(glyph)))?;
    let ligature = list.lig_glyphs().get(usize::try_from(index).ok()?).ok()?;
    if usize::from(ligature.caret_count()) != count - 1 {
        return None;
    }
    let mut edges = Vec::with_capacity(count + 1);
    edges.push(0.0);
    for caret in ligature.caret_values().iter() {
        let coordinate = match caret.ok()? {
            CaretValue::Format1(value) => value.coordinate(),
            _ => return None,
        };
        let x = coordinate as f32 * factor + offset;
        if !x.is_finite() || x <= *edges.last()? || x >= width {
            return None;
        }
        edges.push(x);
    }
    edges.push(width);
    Some(edges)
}

#[cfg(test)]
thread_local! {static BOUNDARY_PROBES: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};}
fn boundary_slice(boundaries: &[usize], source: Range<usize>) -> &[usize] {
    let lo = boundaries.partition_point(|b| {
        count_probe();
        *b < source.start
    });
    let hi = boundaries.partition_point(|b| {
        count_probe();
        *b <= source.end
    });
    &boundaries[lo..hi]
}
fn count_probe() {
    #[cfg(test)]
    BOUNDARY_PROBES.with(|c| c.set(c.get() + 1));
}
#[cfg(test)]
pub(super) fn take_boundary_probes() -> usize {
    BOUNDARY_PROBES.with(|c| c.replace(0))
}

#[cfg(test)]
thread_local! {static METADATA_BUILDS:std::cell::Cell<usize>=const {std::cell::Cell::new(0)}; static ROW_BYTES:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};}
fn count_metadata_build() {
    #[cfg(test)]
    METADATA_BUILDS.with(|c| c.set(c.get() + 1));
}
fn count_row_bytes(bytes: usize) {
    let _ = bytes;
    #[cfg(test)]
    ROW_BYTES.with(|c| c.set(c.get() + bytes));
}
#[cfg(test)]
pub(super) fn take_metadata_builds() -> usize {
    METADATA_BUILDS.with(|c| c.replace(0))
}
#[cfg(test)]
pub(super) fn take_row_bytes() -> usize {
    ROW_BYTES.with(|c| c.replace(0))
}
