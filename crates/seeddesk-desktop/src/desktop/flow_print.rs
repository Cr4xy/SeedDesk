//! Set a short edition in the unoccupied parts of the desktop. The only
//! live input to the typesetter is a list of rectangles. Placements reuse
//! shaped word images, so a new break need not send the pixels again.

use super::*;
use layout::{flow, Page, Word};
use seeddesk_ui::appearance::{
    self as visual,
    theme::{
        self,
        flow_print::{Edition, FlowPrint},
    },
};

mod layout;
mod press;
#[cfg(test)]
mod tests;

const MAX_PAGES: usize = 4;
const MAX_CUTS: usize = 64;
const MAX_WORDS: usize = 160;
const MAX_BYTES: usize = 16 * 1024 * 1024;

struct Story {
    heads: [&'static str; 2],
    paragraphs: &'static [&'static str],
}

fn edition(edition: Edition) -> Story {
    match edition {
        Edition::NightFerry => Story {
            heads: ["The Night Ferry", "A T L A S    O F    S M A L L    W A T E R S"],
            paragraphs: &[
                "A red boat came down the street last night. There was no river, only the rain between the stones and the long light from the bakery.",
                "My father was at the oars. He had been dead for seven winters, but his cuffs were still wet from washing the cups.",
                "He made room for me. I sat beside a sack of flour. We went under the little bridge of his hands, out past the last warm window.",
                "All the way home I could hear the bread rise.",
                "At dawn the baker found a single silver fish in the flour. He drew a door in the dust with one finger and let it go.",
            ],
        },
        Edition::Orchard => Story {
            heads: ["Borrowed Light", "T H E    O R C H A R D"],
            paragraphs: &[
                "I carried a ladder across the snow. The trees were empty and the moon was low enough to pick.",
                "In the pocket of my coat it gave off a small blue heat. Every dog in town followed me home.",
                "My sister was awake. She peeled the moon in one long piece and hung the rind above the stove.",
                "All winter we ate the light by the spoonful. By spring there was just enough left for a seed.",
            ],
        },
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Sheet {
    grid: OutputGrid,
    page: Page,
}

struct Impression {
    sheet: Sheet,
    cuts: Vec<Rect>,
    solids: Vec<SolidSceneElement>,
    images: Vec<RasterSceneElement>,
    forme: Rc<Forme>,
}

struct Cache {
    theme: Arc<theme::Theme>,
    pages: Vec<Impression>,
}

thread_local! {
    static HELD: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

// Use the shell's work area, including its reserved edges, with a clear
// outside margin for the desktop grid. If more columns are occupied, keep
// clear of the entire occupied strip. Only placement bounds are consulted.
fn sheet(
    state: &DesktopState,
    index: usize,
    output: ShellOutput,
    spec: FlowPrint,
) -> Option<Sheet> {
    let grid = OutputGrid::of(state, index);
    let mut area = work_area(output);
    if !living_background::output_shows_built_in(state, index)
        || state
            .displays
            .get(index)
            .is_some_and(|d| d.mirror_of.is_some())
        || state
            .background_rasters
            .iter()
            .any(|r| r.rectangle.intersects(area))
    {
        return None;
    }
    let mut offset = 0;
    if primary_display(state) == Some(index) {
        offset = DESKTOP_MARGIN + DESKTOP_TILE_WIDTH;
        let units = i64::from(SCENE_UNITS_PER_PIXEL);
        for solid in &state.background {
            if solid.rectangle.intersects(area) {
                let edge = (solid.rectangle.right() + units - 1).div_euclid(units) as i32;
                offset = offset.max(edge - area.x + DESKTOP_TILE_WIDTH / 2);
            }
        }
    }
    area.x += offset;
    area.width -= offset;
    let page = Page::new(area, spec)?;
    (grid.device_offset(page.size) <= 96).then_some(Sheet { grid, page })
}

fn exclusions(state: &DesktopState, sheet: Sheet) -> Option<Vec<Rect>> {
    let mut cuts = Vec::new();
    let pad = sheet.page.gutter;
    for r in theme_access::window_extents(state) {
        if !SceneRect::from_logical(r).intersects(sheet.grid.output) {
            continue;
        }
        if cuts.len() == MAX_CUTS {
            return None;
        }
        cuts.push(Rect {
            x: r.x - pad,
            y: r.y - pad,
            width: r.width + 2 * pad,
            height: r.height + 2 * pad,
        });
    }
    cuts.sort_unstable_by_key(|r| (r.x, r.y, r.width, r.height));
    Some(cuts)
}

// One set of type for the whole edition. A moving cut changes the
// line breaks, never the shape or advance of an English word.
struct Forme {
    blocks: press::Blocks,
    font: ShellFont,
    heads: [&'static str; 2],
    text: Vec<&'static str>,
    words: Vec<Word>,
    space: i32,
}

impl Forme {
    fn new(sheet: Sheet, spec: FlowPrint) -> Option<Self> {
        let story = edition(spec.edition);
        let page = sheet.page;
        let font = ShellFont {
            face: theme::Face::DejavuSerif,
            size: page.size as f32,
            line_height: page.pitch,
        };
        let mut text = Vec::new();
        let mut words = Vec::new();
        for paragraph in story.paragraphs {
            let mut parts = paragraph.split_whitespace().peekable();
            while let Some(word) = parts.next() {
                if words.len() >= MAX_WORDS {
                    return None;
                }
                text.push(word);
                words.push(Word {
                    width: shell_line(font, word).width.ceil() as i32,
                    paragraph_end: parts.peek().is_none(),
                });
            }
        }
        let space = text_width(font, " ");
        Some(Self {
            blocks: press::Blocks::new(sheet),
            font,
            heads: story.heads,
            text,
            words,
            space,
        })
    }
}

impl Impression {
    fn set(sheet: Sheet, cuts: Vec<Rect>, spec: FlowPrint, forme: Rc<Forme>) -> Option<Self> {
        let layout = flow(
            sheet.page,
            &cuts,
            &forme.words,
            forme.space,
            spec.illuminated,
        );
        let mut press = press::Press::new(sheet, &forme.blocks);
        if let Some(initial) = layout.initial {
            press.initial(initial, forme.text[0])?;
        }
        for line in &layout.lines {
            let mut x = line.area.x + 1;
            for index in line.words.clone() {
                press.word(forme.font, forme.text[index], x, line.area.y)?;
                x += forme.words[index].width + forme.space;
            }
        }
        if !layout.lines.is_empty() {
            press.stationery(forme.heads, &cuts)?;
        }
        Some(Self {
            sheet,
            cuts,
            solids: press.solids,
            images: press.images,
            forme,
        })
    }
}

// At this point the ordinary scene and its capture copy have already met
// the detail ladder. Decorative art may spend only what remains.
fn fits(state: &DesktopState, solids: usize, extra: usize, bytes: usize) -> bool {
    backgrounds::art_fits(state, solids, extra, bytes)
}

/// Must run unconditionally after trusted overlays/held-text check so shared backgrounds never
/// survive protection on any display.
pub(super) fn lay_out(state: &mut DesktopState, private_input: bool) {
    let theme = theme::current();
    let Some(spec) = theme.flow_print.filter(|_| {
        !private_input
            && !shown_text::holding()
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        HELD.with(|held| *held.borrow_mut() = None);
        return;
    };
    HELD.with(|held| {
        let mut cache = held.borrow_mut();
        let mut old = cache
            .take()
            .filter(|old| Arc::ptr_eq(&old.theme, &theme))
            .map(|c| c.pages)
            .unwrap_or_default();
        let outputs = shell_outputs(state);
        let primary = primary_display(state);
        let ordered = primary
            .into_iter()
            .filter(|&index| index < outputs.len())
            .chain((0..outputs.len()).filter(|&index| Some(index) != primary));
        let mut pages = Vec::new();
        let (mut solids, mut count, mut bytes) = (0, 0, 0);
        for index in ordered {
            if pages.len() == MAX_PAGES {
                break;
            }
            let output = outputs[index];
            let Some(sheet) = sheet(state, index, output, spec) else {
                continue;
            };
            let Some(cuts) = exclusions(state, sheet) else {
                continue;
            };
            let previous = old
                .iter()
                .position(|p| p.sheet == sheet)
                .map(|i| old.swap_remove(i));
            let page = match previous {
                Some(page) if page.cuts == cuts => page,
                other => {
                    let Some(forme) = other
                        .map(|page| page.forme)
                        .or_else(|| Forme::new(sheet, spec).map(Rc::new))
                    else {
                        continue;
                    };
                    let Some(page) = Impression::set(sheet, cuts, spec, forme) else {
                        continue;
                    };
                    page
                }
            };
            let size = page
                .images
                .iter()
                .map(|r| r.image.pixels.len())
                .sum::<usize>();
            if bytes + size > MAX_BYTES
                || !fits(
                    state,
                    solids + page.solids.len(),
                    count + page.images.len(),
                    bytes + size,
                )
            {
                continue;
            }
            solids += page.solids.len();
            bytes += size;
            count += page.images.len();
            pages.push(page);
        }
        if pages.is_empty() {
            return;
        }
        // Front to back: desktop icons, ink rasters, then column rules.
        let before = state.background.len() as u32;
        for page in &pages {
            state.background.extend(page.solids.iter().cloned());
            state
                .background_rasters
                .extend(page.images.iter().cloned().map(|mut image| {
                    image.solid_elements_before = before;
                    image
                }));
        }
        *cache = Some(Cache { theme, pages });
    });
}
