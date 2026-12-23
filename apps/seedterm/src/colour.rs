//! Cells store semantic colour tags rather than pixels; `Palette` resolves pixels at draw time so
//! reverse video, dim, and selection apply uniformly in one place.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Colour {
    /// Whatever the window's own foreground or background is. A cell that was
    /// never given a colour keeps this, so changing the theme changes it.
    #[default]
    Default,
    /// One of the 256 indexed colours: 0-7 the ordinary set, 8-15 the bright
    /// set, 16-231 the 6x6x6 cube, 232-255 the greyscale ramp.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// SGR cell attributes packed as a `u8` bitset instead of booleans to keep scrollback memory small.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attributes(u8);

impl Attributes {
    pub const BOLD: Self = Self(1 << 0);
    pub const DIM: Self = Self(1 << 1);
    pub const ITALIC: Self = Self(1 << 2);
    pub const UNDERLINE: Self = Self(1 << 3);
    pub const BLINK: Self = Self(1 << 4);
    pub const REVERSE: Self = Self(1 << 5);
    pub const HIDDEN: Self = Self(1 << 6);
    pub const STRIKETHROUGH: Self = Self(1 << 7);

    pub const NONE: Self = Self(0);

    pub const fn holds(self, flag: Self) -> bool {
        self.0 & flag.0 != 0
    }

    pub fn insert(&mut self, flag: Self) {
        self.0 |= flag.0;
    }

    pub fn remove(&mut self, flag: Self) {
        self.0 &= !flag.0;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub foreground: Colour,
    pub background: Colour,
    pub attributes: Attributes,
}

impl Style {
    pub const PLAIN: Self = Self {
        foreground: Colour::Default,
        background: Colour::Default,
        attributes: Attributes::NONE,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub character: char,
    pub style: Style,
}

/// Marker after a double-width char; not a space so selection copy and cursor placement skip it.
pub const WIDE_TAIL: char = '\u{0}';

impl Cell {
    pub const BLANK: Self = Self {
        character: ' ',
        style: Style::PLAIN,
    };

    /// A blank cell that keeps a background colour, which is what erasing
    /// with a coloured background leaves behind.
    pub const fn erased(style: Style) -> Self {
        Self {
            character: ' ',
            // An erased cell shows only its background, so carrying the old
            // underline or reverse flag over would draw a mark on nothing.
            style: Style {
                foreground: style.foreground,
                background: style.background,
                attributes: Attributes::NONE,
            },
        }
    }

    pub const fn is_wide_tail(self) -> bool {
        matches!(self.character, WIDE_TAIL)
    }
}

impl Style {
    pub fn encode(self, out: &mut crate::wire::Writer) {
        for colour in [self.foreground, self.background] {
            match colour {
                Colour::Default => out.u8(0),
                Colour::Indexed(index) => {
                    out.u8(1);
                    out.u8(index);
                }
                Colour::Rgb(red, green, blue) => {
                    out.u8(2);
                    out.u8(red);
                    out.u8(green);
                    out.u8(blue);
                }
            }
        }
        out.u8(self.attributes.0);
    }

    pub fn decode(input: &mut crate::wire::Reader<'_>) -> crate::wire::Result<Self> {
        let mut colour = || -> crate::wire::Result<Colour> {
            Ok(match input.u8()? {
                0 => Colour::Default,
                1 => Colour::Indexed(input.u8()?),
                2 => Colour::Rgb(input.u8()?, input.u8()?, input.u8()?),
                _ => return Err(crate::wire::Malformed("a kind of colour there is none of")),
            })
        };
        let foreground = colour()?;
        let background = colour()?;
        Ok(Self {
            foreground,
            background,
            attributes: Attributes(input.u8()?),
        })
    }
}

impl Default for Cell {
    fn default() -> Self {
        Self::BLANK
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub foreground: u32,
    pub background: u32,
    /// The sixteen named colours. Everything above them is arithmetic.
    pub named: [u32; 16],
    pub selection: u32,
    pub cursor: u32,
    pub cursor_text: u32,
}

impl Palette {
    /// Resolves an indexed colour; indices 16-255 use the standard's arithmetic instead of a
    /// handwritten 216-entry table.
    #[must_use]
    pub fn indexed(&self, index: u8) -> u32 {
        match index {
            0..=15 => self.named[usize::from(index)],
            16..=231 => {
                let index = u32::from(index) - 16;
                let level = |value: u32| -> u32 {
                    // The cube's steps are 0, 95, 135, 175, 215, 255.
                    if value == 0 {
                        0
                    } else {
                        55 + value * 40
                    }
                };
                let red = level(index / 36);
                let green = level((index / 6) % 6);
                let blue = level(index % 6);
                0xff00_0000 | (red << 16) | (green << 8) | blue // theme-ratchet: content
            }
            232..=255 => {
                let step = (u32::from(index) - 232) * 10 + 8;
                0xff00_0000 | (step << 16) | (step << 8) | step // theme-ratchet: content
            }
        }
    }

    #[must_use]
    pub fn resolve(&self, style: Style, reverse_screen: bool) -> (u32, u32) {
        let mut foreground = match style.foreground {
            Colour::Default => self.foreground,
            // Bold has brightened the first eight colours since the hardware
            // terminals that had no bright set, and programs still rely on it.
            Colour::Indexed(index) if index < 8 && style.attributes.holds(Attributes::BOLD) => {
                self.indexed(index + 8)
            }
            Colour::Indexed(index) => self.indexed(index),
            Colour::Rgb(red, green, blue) => pixel(red, green, blue),
        };
        let mut background = match style.background {
            Colour::Default => self.background,
            Colour::Indexed(index) => self.indexed(index),
            Colour::Rgb(red, green, blue) => pixel(red, green, blue),
        };
        if style.attributes.holds(Attributes::DIM) {
            foreground = seeddesk_app_drawing::canvas::mix(background, foreground, 0.6);
        }
        if style.attributes.holds(Attributes::REVERSE) != reverse_screen {
            std::mem::swap(&mut foreground, &mut background);
        }
        if style.attributes.holds(Attributes::HIDDEN) {
            foreground = background;
        }
        (foreground, background)
    }
}

#[must_use]
pub const fn pixel(red: u8, green: u8, blue: u8) -> u32 {
    0xff00_0000 | ((red as u32) << 16) | ((green as u32) << 8) | (blue as u32) // theme-ratchet: content
}

/// Minimum WCAG AA normal-text contrast ratio enforced when SeedTerm overrides
/// a cell's background for selection or Find match highlights.
pub const MIN_HIGHLIGHT_CONTRAST: f64 = 4.5;

fn linear_channel(byte: u8) -> f64 {
    let s = f64::from(byte) / 255.0;
    if s <= 0.03928 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Relative luminance in `[0.0, 1.0]` per WCAG 2.1.
#[must_use]
pub fn relative_luminance(argb: u32) -> f64 {
    let r = linear_channel(((argb >> 16) & 0xff) as u8);
    let g = linear_channel(((argb >> 8) & 0xff) as u8);
    let b = linear_channel((argb & 0xff) as u8);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2.1 contrast ratio in `[1.0, 21.0]`.
#[must_use]
pub fn contrast_ratio(a: u32, b: u32) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Keeps `foreground` when it already meets [`MIN_HIGHLIGHT_CONTRAST`] against
/// an app-supplied highlight `background`; otherwise picks the best contrasting
/// terminal ink (`light_fallback`, `dark_fallback`, or pure white/black if
/// neither reaches 4.5:1).
#[must_use]
pub fn contrasting_foreground(
    foreground: u32,
    background: u32,
    light_fallback: u32,
    dark_fallback: u32,
) -> u32 {
    if contrast_ratio(foreground, background) >= MIN_HIGHLIGHT_CONTRAST {
        return foreground;
    }
    let light_ratio = contrast_ratio(light_fallback, background);
    let dark_ratio = contrast_ratio(dark_fallback, background);
    let (best_palette, best_ratio) = if light_ratio >= dark_ratio {
        (light_fallback, light_ratio)
    } else {
        (dark_fallback, dark_ratio)
    };
    if best_ratio >= MIN_HIGHLIGHT_CONTRAST {
        return best_palette;
    }
    let white = pixel(0xff, 0xff, 0xff);
    let black = pixel(0x00, 0x00, 0x00);
    if contrast_ratio(white, background) >= contrast_ratio(black, background) {
        white
    } else {
        black
    }
}

#[cfg(test)]
mod tests {
    use super::{Attributes, Cell, Colour, Palette, Style, WIDE_TAIL};
    use crate::theme;

    fn palette() -> Palette {
        theme::palette()
    }

    #[test]
    fn attributes_are_set_and_cleared_one_at_a_time() {
        let mut attributes = Attributes::NONE;
        assert!(!attributes.holds(Attributes::BOLD));
        attributes.insert(Attributes::BOLD);
        attributes.insert(Attributes::UNDERLINE);
        assert!(attributes.holds(Attributes::BOLD));
        assert!(attributes.holds(Attributes::UNDERLINE));
        attributes.remove(Attributes::BOLD);
        assert!(!attributes.holds(Attributes::BOLD));
        assert!(attributes.holds(Attributes::UNDERLINE));
    }

    #[test]
    fn the_colour_cube_and_the_grey_ramp_are_the_standards_arithmetic() {
        let palette = palette();
        assert_eq!(palette.indexed(1), palette.named[1]);
        assert_eq!(palette.indexed(16), 0xff00_0000);
        assert_eq!(palette.indexed(231), 0xffff_ffff);
        assert_eq!(palette.indexed(196), 0xffff_0000);
        assert_eq!(palette.indexed(232), 0xff08_0808);
        assert_eq!(palette.indexed(255), 0xffee_eeee);
    }

    #[test]
    fn the_named_terminal_colours_are_vivid() {
        let palette = palette();
        for (index, colour) in palette.named.iter().enumerate() {
            if matches!(index, 0 | 7 | 8 | 15) {
                continue;
            }
            let channels = [(colour >> 16) & 0xff, (colour >> 8) & 0xff, colour & 0xff];
            let chroma = channels.iter().max().unwrap() - channels.iter().min().unwrap();
            assert!(
                chroma >= 120,
                "ANSI colour {index} has only {chroma} levels of chroma"
            );
        }
    }

    #[test]
    fn a_plain_cell_takes_the_windows_own_colours() {
        let palette = palette();
        let (foreground, background) = palette.resolve(Style::PLAIN, false);
        assert_eq!(foreground, palette.foreground);
        assert_eq!(background, palette.background);
    }

    #[test]
    fn reverse_video_swaps_and_two_reverses_do_not() {
        let palette = palette();
        let mut style = Style::PLAIN;
        style.attributes.insert(Attributes::REVERSE);
        assert_eq!(
            palette.resolve(style, false),
            (palette.background, palette.foreground)
        );
        assert_eq!(
            palette.resolve(style, true),
            (palette.foreground, palette.background),
            "a reversed cell on a reversed screen is the ordinary way round"
        );
    }

    #[test]
    fn bold_brightens_only_the_first_eight_indexed_colours() {
        let palette = palette();
        let mut style = Style {
            foreground: Colour::Indexed(1),
            ..Style::PLAIN
        };
        assert_eq!(palette.resolve(style, false).0, palette.indexed(1));
        style.attributes.insert(Attributes::BOLD);
        assert_eq!(palette.resolve(style, false).0, palette.indexed(9));

        let mut exact = Style {
            foreground: Colour::Rgb(10, 20, 30),
            ..Style::PLAIN
        };
        exact.attributes.insert(Attributes::BOLD);
        assert_eq!(palette.resolve(exact, false).0, 0xff0a_141e);
    }

    #[test]
    fn a_hidden_cell_draws_its_character_in_its_own_background() {
        let palette = palette();
        let mut style = Style::PLAIN;
        style.attributes.insert(Attributes::HIDDEN);
        let (foreground, background) = palette.resolve(style, false);
        assert_eq!(foreground, background);
    }

    #[test]
    fn erasing_keeps_the_colours_and_drops_the_marks() {
        let mut style = Style {
            foreground: Colour::Indexed(3),
            background: Colour::Indexed(4),
            attributes: Attributes::NONE,
        };
        style.attributes.insert(Attributes::UNDERLINE);
        let cell = Cell::erased(style);
        assert_eq!(cell.character, ' ');
        assert_eq!(cell.style.background, Colour::Indexed(4));
        assert!(
            !cell.style.attributes.holds(Attributes::UNDERLINE),
            "an erased cell would otherwise be a row of underscores"
        );
    }

    #[test]
    fn the_tail_of_a_wide_character_is_not_a_space() {
        let tail = Cell {
            character: WIDE_TAIL,
            style: Style::PLAIN,
        };
        assert!(tail.is_wide_tail());
        assert!(!Cell::BLANK.is_wide_tail());
    }

    #[test]
    fn highlight_foreground_enforces_wcag_aa_contrast() {
        let palette = palette();
        let bright_yellow = super::pixel(0xf2, 0xc9, 0x4c);
        let dark_selection = super::pixel(0x2b, 0x57, 0x98);
        let light_selection = super::pixel(0xc2, 0xd6, 0xf2);

        // Light foreground on bright Find match flips to dark ink.
        let on_yellow = super::contrasting_foreground(
            palette.foreground,
            bright_yellow,
            palette.foreground,
            palette.background,
        );
        assert_eq!(on_yellow, palette.background);
        assert!(super::contrast_ratio(on_yellow, bright_yellow) >= super::MIN_HIGHLIGHT_CONTRAST);

        // Light foreground on dark selection already meets 4.5:1 and is kept.
        let kept = super::contrasting_foreground(
            palette.foreground,
            dark_selection,
            palette.foreground,
            palette.background,
        );
        assert_eq!(kept, palette.foreground);

        // Dark blue foreground on dark selection flips to light ink.
        let on_dark_sel = super::contrasting_foreground(
            palette.named[0],
            dark_selection,
            palette.foreground,
            palette.background,
        );
        assert_eq!(on_dark_sel, palette.foreground);
        assert!(
            super::contrast_ratio(on_dark_sel, dark_selection) >= super::MIN_HIGHLIGHT_CONTRAST
        );

        // Light foreground on a light-theme selection flips to dark ink.
        let on_light_sel = super::contrasting_foreground(
            palette.foreground,
            light_selection,
            palette.foreground,
            palette.background,
        );
        assert_eq!(on_light_sel, palette.background);
        assert!(
            super::contrast_ratio(on_light_sel, light_selection) >= super::MIN_HIGHLIGHT_CONTRAST
        );
    }
}
