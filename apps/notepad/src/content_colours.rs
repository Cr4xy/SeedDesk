//! Colours of what a document says rather than of the window around it: syntax, the two sides of a
//! comparison, and a rendered Markdown page. They follow the theme's scheme, so a light theme's
//! dark ink never stands on a wash made for a dark one.

use seeddesk_app_drawing::theme;
use seeddesk_ui::appearance::{self, theme::Scheme};

use crate::highlight::Token;

/// The least contrast text keeps from what is under it (WCAG 2 AA).
const READABLE: f64 = 4.5;

struct Palette {
    key: u32,
    string: u32,
    number: u32,
    literal: u32,
    keyword: u32,
    type_name: u32,
    function: u32,
    annotation: u32,
    link: u32,
    code_text: u32,
    quote_bar: u32,
    rule: u32,
    grounds: Grounds,
}

/// What text stands on. High contrast takes every area most of the way to
/// the page's own colour, so it starts from stronger ones that stay apart.
struct Grounds {
    went_out: u32,
    went_out_strong: u32,
    came_in: u32,
    came_in_strong: u32,
    filler_stripe: u32,
    code_box: u32,
    table_head: u32,
}

const DARK: Palette = Palette {
    key: 0xff7c_c4fa,        // theme-ratchet: content
    string: 0xffa5_d6a7,     // theme-ratchet: content
    number: 0xfff2_b77a,     // theme-ratchet: content
    literal: 0xffc7_92ea,    // theme-ratchet: content
    keyword: 0xffff_8fa3,    // theme-ratchet: content
    type_name: 0xffff_d479,  // theme-ratchet: content
    function: 0xff82_aaff,   // theme-ratchet: content
    annotation: 0xff80_cbc4, // theme-ratchet: content
    link: 0xff7f_b0f0,       // theme-ratchet: content
    code_text: 0xffe8_c07a,  // theme-ratchet: content
    quote_bar: 0xff5b_6b8c,  // theme-ratchet: content
    rule: 0xff5f_6979,       // theme-ratchet: content
    grounds: Grounds {
        went_out: 0xff3d_1f25,        // theme-ratchet: content
        went_out_strong: 0xff78_2e39, // theme-ratchet: content
        came_in: 0xff1b_3a27,         // theme-ratchet: content
        came_in_strong: 0xff2a_6a3c,  // theme-ratchet: content
        filler_stripe: 0xff24_2932,   // theme-ratchet: content
        code_box: 0xff22_262e,        // theme-ratchet: content
        table_head: 0xff23_272f,      // theme-ratchet: content
    },
};

const LIGHT: Palette = Palette {
    key: 0xff0b_5394,        // theme-ratchet: content
    string: 0xff1f_6235,     // theme-ratchet: content
    number: 0xff8a_3f00,     // theme-ratchet: content
    literal: 0xff7a_2a9c,    // theme-ratchet: content
    keyword: 0xffa8_1e45,    // theme-ratchet: content
    type_name: 0xff6f_5000,  // theme-ratchet: content
    function: 0xff2b_4bb5,   // theme-ratchet: content
    annotation: 0xff0a_615c, // theme-ratchet: content
    link: 0xff1f_55a5,       // theme-ratchet: content
    code_text: 0xff7a_4300,  // theme-ratchet: content
    quote_bar: 0xff7c_86a0,  // theme-ratchet: content
    rule: 0xff85_8a94,       // theme-ratchet: content
    grounds: Grounds {
        went_out: 0xfffb_e3e3,        // theme-ratchet: content
        went_out_strong: 0xfff3_c3c4, // theme-ratchet: content
        came_in: 0xffdf_f1e0,         // theme-ratchet: content
        came_in_strong: 0xffb7_dfbd,  // theme-ratchet: content
        filler_stripe: 0xffe6_e3da,   // theme-ratchet: content
        code_box: 0xffef_ece4,        // theme-ratchet: content
        table_head: 0xffe8_e4da,      // theme-ratchet: content
    },
};

const DARK_HIGH_CONTRAST: Grounds = Grounds {
    went_out: 0xffa3_3a4a,        // theme-ratchet: content
    went_out_strong: 0xffff_8f9c, // theme-ratchet: content
    came_in: 0xff2f_8a4a,         // theme-ratchet: content
    came_in_strong: 0xff8c_f0a6,  // theme-ratchet: content
    filler_stripe: 0xff24_2932,   // theme-ratchet: content
    code_box: 0xff5a_6070,        // theme-ratchet: content
    table_head: 0xff7c_8494,      // theme-ratchet: content
};

const LIGHT_HIGH_CONTRAST: Grounds = Grounds {
    went_out: 0xfff2_b4b4,        // theme-ratchet: content
    went_out_strong: 0xffa0_1824, // theme-ratchet: content
    came_in: 0xffa8_dcae,         // theme-ratchet: content
    came_in_strong: 0xff0c_6a26,  // theme-ratchet: content
    filler_stripe: 0xffe6_e3da,   // theme-ratchet: content
    code_box: 0xffd8_d2c4,        // theme-ratchet: content
    table_head: 0xffc4_bdac,      // theme-ratchet: content
};

fn palette() -> &'static Palette {
    match appearance::scheme() {
        Scheme::Dark => &DARK,
        Scheme::Light => &LIGHT,
    }
}

fn grounds() -> &'static Grounds {
    match (appearance::scheme(), appearance::high_contrast()) {
        (Scheme::Dark, false) => &DARK.grounds,
        (Scheme::Light, false) => &LIGHT.grounds,
        (Scheme::Dark, true) => &DARK_HIGH_CONTRAST,
        (Scheme::Light, true) => &LIGHT_HIGH_CONTRAST,
    }
}

/// Line numbers and comments, a step quieter than muted text.
#[must_use]
pub fn role_faint_text() -> u32 {
    appearance::theme::with(|t| t.palette.widgets.app_notepad_view_faint_text.argb())
}

#[must_use]
pub fn token_colour(token: Token) -> u32 {
    let palette = palette();
    match token {
        Token::Key => palette.key,
        Token::String => palette.string,
        Token::Number => palette.number,
        Token::Literal => palette.literal,
        Token::Punctuation => theme::role_text_muted(),
        Token::Comment => role_faint_text(),
        Token::Invalid => theme::role_text_error(),
        Token::Keyword => palette.keyword,
        Token::Type => palette.type_name,
        Token::Function => palette.function,
        Token::Annotation => palette.annotation,
    }
}

/// A line that went out.
#[must_use]
pub fn went_out() -> u32 {
    grounds().went_out
}
/// The words on a line that went out which are no longer there.
#[must_use]
pub fn went_out_strong() -> u32 {
    grounds().went_out_strong
}
/// A line that came in.
#[must_use]
pub fn came_in() -> u32 {
    grounds().came_in
}
/// The words on a line that came in which were not there before.
#[must_use]
pub fn came_in_strong() -> u32 {
    grounds().came_in_strong
}
#[must_use]
pub fn filler_stripe() -> u32 {
    grounds().filler_stripe
}

/// A link is drawn in its colour in the characters too, while a click would
/// open it.
#[must_use]
pub fn link() -> u32 {
    palette().link
}
#[must_use]
pub fn code_text() -> u32 {
    palette().code_text
}
#[must_use]
pub fn code_box() -> u32 {
    grounds().code_box
}
#[must_use]
pub fn quote_bar() -> u32 {
    palette().quote_bar
}
#[must_use]
pub fn rule() -> u32 {
    palette().rule
}
#[must_use]
pub fn table_head() -> u32 {
    grounds().table_head
}

fn rgb(argb: u32) -> [u8; 3] {
    let [_, r, g, b] = argb.to_be_bytes();
    [r, g, b]
}

/// `ink`, moved towards the theme's text only as far as it must be to read on
/// `ground`. High contrast keeps text and areas apart by itself.
#[must_use]
fn readable(ink: u32, ground: u32) -> u32 {
    if appearance::high_contrast() {
        return ink;
    }
    const STEPS: u32 = 16;
    let (from, to) = (rgb(ink), rgb(theme::role_text()));
    let reads = |colour| appearance::contrast_ratio(colour, rgb(ground)) >= READABLE;
    let [r, g, b] = (0..STEPS)
        .map(|step| {
            std::array::from_fn(|channel| {
                let mixed =
                    u32::from(from[channel]) * (STEPS - step) + u32::from(to[channel]) * step;
                (mixed / STEPS) as u8
            })
        })
        .find(|colour| reads(*colour))
        .unwrap_or(to);
    u32::from_be_bytes([0xff, r, g, b])
}

/// The colour of every token, and of plain text, on one ground.
pub struct Inks {
    text: u32,
    tokens: [u32; Token::ALL.len()],
}

impl Inks {
    /// On the page itself.
    #[must_use]
    pub fn plain() -> Self {
        Self {
            text: theme::role_text(),
            tokens: Token::ALL.map(token_colour),
        }
    }

    #[must_use]
    pub fn on(ground: u32) -> Self {
        Self {
            text: theme::role_text(),
            tokens: Token::ALL.map(|token| readable(token_colour(token), ground)),
        }
    }

    #[must_use]
    pub fn of(&self, token: Option<Token>) -> u32 {
        token.map_or(self.text, |token| self.tokens[token as usize])
    }
}

/// Everything a rendered page is coloured with, for knowing when one laid out
/// earlier no longer matches the theme.
pub type PageColours = [u32; 8 + Token::ALL.len()];

#[must_use]
pub fn page_colours() -> PageColours {
    let own = [
        theme::role_text(),
        theme::role_text_muted(),
        link(),
        code_text(),
        code_box(),
        quote_bar(),
        rule(),
        table_head(),
    ];
    std::array::from_fn(|index| {
        own.get(index)
            .copied()
            .unwrap_or_else(|| token_colour(Token::ALL[index - own.len()]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::AppearanceGuard;
    use appearance::theme::{ThemeName, SHIPPED};
    use appearance::Ink;

    /// Runs `check` under every shipped theme, with high contrast off and on.
    fn under_every_theme(mut check: impl FnMut(&str)) {
        let guard = AppearanceGuard::new();
        let (mut light, mut dark) = (0, 0);
        for shipped in SHIPPED {
            for high_contrast in [false, true] {
                guard.adopt_with(|snapshot| {
                    snapshot.theme = None;
                    snapshot.preferences.theme =
                        ThemeName::new(shipped.name).expect("a shipped theme's name");
                    snapshot.preferences.high_contrast = high_contrast;
                });
                assert_eq!(appearance::high_contrast(), high_contrast);
                check(&format!("{} (high contrast {high_contrast})", shipped.name));
            }
            match appearance::scheme() {
                Scheme::Light => light += 1,
                Scheme::Dark => dark += 1,
            }
        }
        assert_eq!(light + dark, SHIPPED.len());
        assert!(light >= 8 && dark >= 19, "{light} light, {dark} dark");
    }

    /// The contrast of two colours as the window draws them, high contrast
    /// included.
    fn drawn_ratio((ink, kind): (u32, Ink), ground: u32) -> f64 {
        appearance::contrast_ratio(
            rgb(appearance::presented_argb(ink, kind)),
            rgb(appearance::presented_argb(ground, Ink::Fill)),
        )
    }

    #[track_caller]
    fn holds(theme: &str, what: &str, ink: (u32, Ink), ground: u32, least: f64) {
        let ratio = drawn_ratio(ink, ground);
        assert!(ratio >= least, "{theme}: {what} is {ratio:.2}:1");
    }

    #[test]
    fn every_token_is_numbered_by_its_place() {
        for (index, token) in Token::ALL.into_iter().enumerate() {
            assert_eq!(token as usize, index);
        }
    }

    #[test]
    fn every_token_reads_on_the_page_of_every_shipped_theme() {
        under_every_theme(|theme| {
            let inks = Inks::plain();
            for token in Token::ALL {
                assert_eq!(inks.of(Some(token)), token_colour(token));
                holds(
                    theme,
                    &format!("{token:?}"),
                    (token_colour(token), Ink::Text),
                    theme::role_field(),
                    READABLE,
                );
            }
        });
    }

    #[test]
    fn text_and_tokens_read_on_every_comparison_wash_and_the_washes_stay_apart() {
        under_every_theme(|theme| {
            for (name, weak, strong) in [
                ("went out", went_out(), went_out_strong()),
                ("came in", came_in(), came_in_strong()),
            ] {
                for ground in [weak, strong] {
                    let inks = Inks::on(ground);
                    for token in std::iter::once(None).chain(Token::ALL.map(Some)) {
                        let what = format!("{token:?} on {name}");
                        holds(theme, &what, (inks.of(token), Ink::Text), ground, READABLE);
                    }
                }
                let what = format!("{name} beside the page");
                holds(theme, &what, (weak, Ink::Fill), theme::role_field(), 1.1);
                let what = format!("changed words on {name}");
                holds(theme, &what, (strong, Ink::Fill), weak, 1.2);
            }
        });
    }

    #[test]
    fn a_rendered_page_reads_under_every_shipped_theme() {
        under_every_theme(|theme| {
            let field = theme::role_field();
            for ground in [field, code_box(), table_head()] {
                holds(theme, "link", (link(), Ink::Text), ground, READABLE);
                holds(theme, "code", (code_text(), Ink::Text), ground, READABLE);
                holds(
                    theme,
                    "text",
                    (theme::role_text(), Ink::Text),
                    ground,
                    READABLE,
                );
            }
            let inks = Inks::on(code_box());
            for token in Token::ALL {
                holds(
                    theme,
                    &format!("{token:?} in a code block"),
                    (inks.of(Some(token)), Ink::Text),
                    code_box(),
                    READABLE,
                );
            }
            holds(theme, "quote bar", (quote_bar(), Ink::Edge), field, 3.0);
            holds(theme, "rule", (rule(), Ink::Edge), field, 3.0);
        });
    }
}
