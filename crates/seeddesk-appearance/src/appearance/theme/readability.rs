//! Each family declares colour pairs (PAIRS/PAIR_GROUPS) by palette path; accent_ground reads them
//! for accent derivation and tests enforce them under HC off/on and all accents for shipped themes.
//! Non-shipped asset-repository themes are held only to high_contrast_problems.

use super::super::{contrast_ratio, contrasted_in, Ink, Role};
use super::{forms, mutator, settings, shell, widgets, AccentGround, AccentRoles, Color, Theme};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// How far body text stands from what it is drawn on.
pub const TEXT: f64 = 4.5;
/// How far large display text — a clock, a reading meant to be seen from
/// across a room — stands from what it is drawn on.
pub const DISPLAY: f64 = 3.0;
/// How far a mark a person has to see stands from what it is drawn on: a
/// focus ring, an accent mark, an edge that is the only sign of a control.
pub const MARK: f64 = 3.0;
/// Minimum contrast for a selection fill: on dark themes 3:1 prevents carrying muted text, so 1.5
/// suffices.
/// Where even 1.5 would dim text, mark the selection with a cue instead (Pair::cued).
pub const SELECTION: f64 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Text,
    Display,
    Mark,
    Selection,
    /// A disabled or inactive control's text or mark, which readability
    /// guidelines exempt: declared so every text is accounted for, held to
    /// nothing.
    Inactive,
}

impl Need {
    #[must_use]
    pub const fn ratio(self) -> Option<f64> {
        match self {
            Self::Text => Some(TEXT),
            Self::Display => Some(DISPLAY),
            Self::Mark => Some(MARK),
            Self::Selection => Some(SELECTION),
            Self::Inactive => None,
        }
    }

    /// How high contrast presents the colour drawn.
    const fn ink(self) -> Ink {
        match self {
            Self::Text | Self::Display | Self::Inactive => Ink::Text,
            Self::Mark => Ink::Edge,
            Self::Selection => Ink::Fill,
        }
    }
}

/// One colour drawn on another, by the roles' paths below `palette`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub ink: &'static str,
    pub ground: &'static str,
    /// What the ground stands on, when the ground is see-through.
    pub under: Option<&'static str>,
    pub need: Need,
    /// How high contrast presents each side, where the surface drawing them
    /// presents them otherwise than the need says ([`Shown`]).
    pub shown: Shown,
    /// Fallback mark indicating selection when the fill cannot stand apart from ground without
    /// dimming text (Pair::cued).
    pub cue: Option<&'static str>,
}

/// How high contrast presents a pair's sides so the checker measures what is actually seen.
/// Most pairs use Ordinary (ground as area, ink per need); exceptions declare otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// The ground as an area, and the ink as text, an edge or an area as its
    /// need says.
    Ordinary,
    /// A glyph set as text in a small sign, such as a count on a chip or a
    /// letter on a badge: the ink is presented as text whatever its need.
    Glyph,
    /// Mark cut into a small sign (e.g. exclamation in an attention sign): sign is presented as an
    /// edge and cut as an area.
    /// Dark themes yield a bright sign with a dark cut; light themes yield the reverse.
    Cut,
    /// Drawn in its own colours whatever high contrast says, such as the
    /// pointer, which carries its own contrast.
    Kept,
}

impl Pair {
    #[must_use]
    pub const fn text(ink: &'static str, ground: &'static str) -> Self {
        Self::new(ink, ground, Need::Text)
    }
    #[must_use]
    pub const fn display(ink: &'static str, ground: &'static str) -> Self {
        Self::new(ink, ground, Need::Display)
    }
    #[must_use]
    pub const fn mark(ink: &'static str, ground: &'static str) -> Self {
        Self::new(ink, ground, Need::Mark)
    }
    #[must_use]
    pub const fn selection(fill: &'static str, ground: &'static str) -> Self {
        Self::new(fill, ground, Need::Selection)
    }
    #[must_use]
    pub const fn inactive(ink: &'static str, ground: &'static str) -> Self {
        Self::new(ink, ground, Need::Inactive)
    }
    #[must_use]
    pub const fn new(ink: &'static str, ground: &'static str, need: Need) -> Self {
        Self {
            ink,
            ground,
            under: None,
            need,
            shown: Shown::Ordinary,
            cue: None,
        }
    }
    #[must_use]
    pub const fn over(self, under: &'static str) -> Self {
        Self {
            under: Some(under),
            ..self
        }
    }
    #[must_use]
    pub const fn shown(self, shown: Shown) -> Self {
        Self { shown, ..self }
    }
    /// Selection also marked by cue (edge or tab accent): fill needs SELECTION contrast against
    /// ground, or else cue needs MARK contrast against ground.
    /// The cue on the fill is a separate mark pair of its own.
    #[must_use]
    pub const fn cued(self, cue: &'static str) -> Self {
        Self {
            cue: Some(cue),
            ..self
        }
    }

    /// How high contrast presents the ink and the ground.
    const fn inks(&self) -> (Ink, Ink) {
        match self.shown {
            Shown::Ordinary | Shown::Kept => (self.need.ink(), Ink::Fill),
            Shown::Glyph => (Ink::Text, Ink::Fill),
            Shown::Cut => (Ink::Fill, Ink::Edge),
        }
    }
}

/// The status colours one family keeps apart from each other and from its
/// accent, by their paths below `palette`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub warning: Option<&'static str>,
    pub error: Option<&'static str>,
    pub success: Option<&'static str>,
    /// The colour the family marks things in when the theme sets no accent.
    pub accent: &'static str,
}

/// Minimum CIELAB distance (20.0, roughly where flat colours stop looking alike at a glance)
/// between status colours and accent.
/// Also enforced between colours in every Distinct set.
pub const STATUS_DISTANCE: f64 = 20.0;

/// Palette paths for colour-coded categories (chat groups, models, job kinds) kept STATUS_DISTANCE
/// apart.
/// Prevents recolouring from collapsing two categories into the same colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Distinct {
    /// What the colours tell apart, as the checker names the set.
    pub meaning: &'static str,
    pub roles: &'static [&'static str],
}

/// A Cartesian group of readability [`Pair`]s: every ink in `inks` drawn on
/// every ground in `grounds`, sharing one [`Need`] and optional modifiers
/// (`over`, `shown`, `cued`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PairGroup {
    pub inks: &'static [&'static str],
    pub grounds: &'static [&'static str],
    pub under: Option<&'static str>,
    pub need: Need,
    pub shown: Shown,
    pub cue: Option<&'static str>,
}

impl PairGroup {
    const fn new(
        inks: &'static [&'static str],
        grounds: &'static [&'static str],
        need: Need,
    ) -> Self {
        Self {
            inks,
            grounds,
            under: None,
            need,
            shown: Shown::Ordinary,
            cue: None,
        }
    }
    #[must_use]
    pub const fn text(inks: &'static [&'static str], grounds: &'static [&'static str]) -> Self {
        Self::new(inks, grounds, Need::Text)
    }
    #[must_use]
    pub const fn display(inks: &'static [&'static str], grounds: &'static [&'static str]) -> Self {
        Self::new(inks, grounds, Need::Display)
    }
    #[must_use]
    pub const fn mark(inks: &'static [&'static str], grounds: &'static [&'static str]) -> Self {
        Self::new(inks, grounds, Need::Mark)
    }
    #[must_use]
    pub const fn selection(
        fills: &'static [&'static str],
        grounds: &'static [&'static str],
    ) -> Self {
        Self::new(fills, grounds, Need::Selection)
    }
    #[must_use]
    pub const fn inactive(inks: &'static [&'static str], grounds: &'static [&'static str]) -> Self {
        Self::new(inks, grounds, Need::Inactive)
    }
    #[must_use]
    pub const fn over(self, under: &'static str) -> Self {
        Self {
            under: Some(under),
            ..self
        }
    }
    #[must_use]
    pub const fn shown(self, shown: Shown) -> Self {
        Self { shown, ..self }
    }
    #[must_use]
    pub const fn cued(self, cue: &'static str) -> Self {
        Self {
            cue: Some(cue),
            ..self
        }
    }
    fn expand(&self, out: &mut Vec<Pair>) {
        for &ink in self.inks {
            for &ground in self.grounds {
                out.push(Pair {
                    ink,
                    ground,
                    under: self.under,
                    need: self.need,
                    shown: self.shown,
                    cue: self.cue,
                });
            }
        }
    }
}

pub(super) fn pair_groups() -> impl Iterator<Item = &'static PairGroup> {
    shell::PAIR_GROUPS
        .iter()
        .chain(widgets::PAIR_GROUPS)
        .chain(settings::PAIR_GROUPS)
        .chain(mutator::PAIR_GROUPS.iter().flat_map(|groups| groups.iter()))
}

pub fn pairs() -> impl Iterator<Item = &'static Pair> {
    static PAIRS: OnceLock<Vec<Pair>> = OnceLock::new();
    PAIRS
        .get_or_init(|| {
            let mut expanded: Vec<Pair> = shell::PAIRS
                .iter()
                .chain(widgets::PAIRS)
                .chain(forms::PAIRS)
                .chain(settings::PAIRS)
                .chain(mutator::PAIRS.iter().flat_map(|pairs| pairs.iter()))
                .copied()
                .collect();
            for group in pair_groups() {
                group.expand(&mut expanded);
            }
            expanded
        })
        .iter()
}

pub fn distinct_sets() -> impl Iterator<Item = &'static Distinct> {
    shell::DISTINCT
        .iter()
        .chain(widgets::DISTINCT)
        .chain(mutator::DISTINCT.iter().flat_map(|sets| sets.iter()))
}

pub fn statuses() -> impl Iterator<Item = &'static Status> {
    shell::STATUS
        .iter()
        .chain(widgets::STATUS)
        .chain(forms::STATUS)
        .chain(settings::STATUS)
        .chain(mutator::STATUS.iter().flat_map(|statuses| statuses.iter()))
}

/// Every colour role of `theme`'s palette, by its path below `palette`.
#[must_use]
pub fn colours(theme: &Theme) -> BTreeMap<String, Color> {
    let mut found = BTreeMap::new();
    let palette = serde_json::to_value(&theme.palette).expect("a palette is written as JSON");
    gather(&palette, String::new(), &mut found);
    found
}

fn gather(value: &Value, path: String, found: &mut BTreeMap<String, Color>) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                gather(value, path, found);
            }
        }
        Value::String(written) => {
            if let Ok(colour) = Color::parse(written) {
                found.insert(path, colour);
            }
        }
        _ => {}
    }
}

/// Colours no family writes, which stand for each accent role while the
/// roles that follow it are found.
const SENTINELS: [(Role, Color); 6] = [
    (Role::Accent, Color::rgb(1, 2, 3)),
    (Role::Focus, Color::rgb(4, 5, 6)),
    (Role::Selection, Color::rgb(7, 8, 9)),
    (Role::ActiveControl, Color::rgb(10, 11, 12)),
    (Role::PressedControl, Color::rgb(13, 14, 15)),
    (Role::OnAccent, Color::rgb(16, 17, 18)),
];

/// Which accent role each role of `theme`'s palette takes when the theme's
/// accent roles are set, by path: what every family's `follow` does, read
/// off by setting each accent role to a colour no family writes.
#[must_use]
pub fn follows(theme: &Theme) -> BTreeMap<String, Role> {
    let mut marked = theme.clone();
    let roles = AccentRoles {
        accent: Some(SENTINELS[0].1),
        focus: Some(SENTINELS[1].1),
        selection: Some(SENTINELS[2].1),
        active_control: Some(SENTINELS[3].1),
        pressed_control: Some(SENTINELS[4].1),
        on_accent: Some(SENTINELS[5].1),
    };
    marked.palette.shell.follow(&roles);
    marked.palette.widgets.follow(&roles);
    marked.palette.forms.follow(&roles);
    marked.palette.settings.follow(&roles);
    marked.palette.mutator.follow(&roles);
    let before = colours(theme);
    colours(&marked)
        .into_iter()
        .filter_map(|(path, colour)| {
            let role = SENTINELS
                .iter()
                .find(|(_, sentinel)| sentinel.rgb_channels() == colour.rgb_channels())?
                .0;
            (before.get(&path)?.rgb_channels() != colour.rgb_channels()).then_some((path, role))
        })
        .collect()
}

/// Skip pairs already failing in the base theme so accent derivation doesn't crush tints to
/// black/white.
#[must_use]
pub fn accent_ground(theme: &Theme) -> AccentGround {
    let colours = colours(theme);
    let follows = follows(theme);
    let mut ground = AccentGround {
        scheme: theme.scheme,
        marked: Vec::new(),
        over_selection: Vec::new(),
        over_active_controls: Vec::new(),
        over_pressed_controls: Vec::new(),
        accent_over_selection: Vec::new(),
        accent_over_active_controls: Vec::new(),
        accent_over_pressed_controls: Vec::new(),
    };
    let colour = |path: &str| colours.get(path).copied();
    for pair in pairs() {
        let (Some(ratio), Some(ink), Some(surface)) =
            (pair.need.ratio(), colour(pair.ink), colour(pair.ground))
        else {
            continue;
        };
        let under = pair.under.and_then(colour);
        if measured(pair, ink, surface, under, theme, false) + 1e-9 < ratio {
            continue;
        }
        let ink_follows = follows.get(pair.ink).copied();
        let ground_follows = follows.get(pair.ground).copied();
        match (ink_follows, ground_follows) {
            (Some(Role::Accent | Role::Focus), None) if pair.need != Need::Selection => {
                ground.marked.push((
                    Color::from_rgb_array(surface.standing_on(under, theme.scheme)),
                    ratio,
                ));
            }
            (None, Some(Role::Selection)) if pair.need != Need::Selection => {
                ground.over_selection.push((ink, ratio));
            }
            (None, Some(Role::ActiveControl)) if pair.need != Need::Selection => {
                ground.over_active_controls.push((ink, ratio));
            }
            (None, Some(Role::PressedControl)) if pair.need != Need::Selection => {
                ground.over_pressed_controls.push((ink, ratio));
            }
            (Some(Role::Accent | Role::Focus), Some(Role::Selection))
                if pair.need != Need::Selection =>
            {
                ground.accent_over_selection.push(ratio);
            }
            (Some(Role::Accent | Role::Focus), Some(Role::ActiveControl))
                if pair.need != Need::Selection =>
            {
                ground.accent_over_active_controls.push(ratio);
            }
            (Some(Role::Accent | Role::Focus), Some(Role::PressedControl))
                if pair.need != Need::Selection =>
            {
                ground.accent_over_pressed_controls.push(ratio);
            }
            _ => {}
        }
    }
    ground
}

/// Original's ground, which every accent SeedDesk derives without a theme in
/// hand stands on.
pub fn original_ground() -> &'static AccentGround {
    static GROUND: OnceLock<AccentGround> = OnceLock::new();
    GROUND.get_or_init(|| accent_ground(&Theme::original()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shortfall {
    pub pair: Pair,
    pub ratio: f64,
    pub high_contrast: bool,
    /// The chain the pair is a link of, where the theme draws one in order
    /// ([`Bound`]): the reason a shortfall may have no colour that mends it.
    pub chain: Option<Bound>,
}

impl std::fmt::Display for Shortfall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} on {} reads {:.2}:1 where {:?} needs {:.1}:1{}",
            self.pair.ink,
            self.pair.ground,
            self.ratio,
            self.pair.need,
            self.pair.need.ratio().unwrap_or_default(),
            if self.high_contrast {
                " (high contrast)"
            } else {
                ""
            }
        )?;
        if let Some(bound) = &self.chain {
            write!(formatter, "; {bound}")?;
        }
        Ok(())
    }
}

/// Role sandwiched between two pairs (drawn on ground, carrying on it): same-side ends must stand
/// the product of both needs apart (3:1 * 4.5:1 = 13.5:1), and screen effects take more.
/// Fix unsolvable chains by splitting the role (like shell.status.warning and
/// shell.status.on_warning) rather than squeezing ends apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chain {
    /// The pair that draws the role in the middle on its ground.
    pub drawn: Pair,
    /// The pair that draws on the role in the middle.
    pub carrying: Pair,
}

impl Chain {
    #[must_use]
    pub const fn role(&self) -> &'static str {
        self.drawn.ink
    }

    /// How far apart the two ends have to stand when the chain is drawn in
    /// order: the product of both pairs' needs.
    #[must_use]
    pub fn needs(&self) -> f64 {
        self.drawn.need.ratio().unwrap_or(1.0) * self.carrying.need.ratio().unwrap_or(1.0)
    }
}

/// Every chain the families' pairs declare: every role one held pair draws
/// as its ink on a ground of its own, and another draws on. A selection is
/// a link like any other, unless a cue may mark it instead of its fill.
pub fn chains() -> &'static [Chain] {
    static CHAINS: OnceLock<Vec<Chain>> = OnceLock::new();
    CHAINS.get_or_init(|| {
        let held = |pair: &&Pair| {
            pair.need.ratio().is_some() && pair.under.is_none() && pair.cue.is_none()
        };
        let mut found = Vec::new();
        for drawn in pairs().filter(held) {
            for carrying in pairs().filter(held) {
                if carrying.ground == drawn.ink && carrying.ink != drawn.ground {
                    found.push(Chain {
                        drawn: *drawn,
                        carrying: *carrying,
                    });
                }
            }
        }
        found
    })
}

/// A chain a theme draws in order: what is drawn on the role in the middle
/// and the ground under it lie to the same side of it, so the two ends have
/// to stand [`Chain::needs`] apart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bound {
    pub chain: Chain,
    /// What the two ends reach, one beside the other, as the theme writes
    /// them and, where it lays a screen effect, through it at its worst: the
    /// lower.
    pub ends: f64,
    /// Whether any middle-role colour satisfies both pairs through any screen effect.
    /// Searched only over greys because uniform-channel effects treat greys identically to any
    /// colour of equal luminance.
    pub solvable: bool,
}

impl std::fmt::Display for Bound {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Chain { drawn, carrying } = self.chain;
        write!(
            formatter,
            "{} is chained: drawn on {} as {:?} and under {} as {:?}, so {} has to stand \
             {:.1}:1 from {}, and they reach {:.2}:1",
            drawn.ink,
            drawn.ground,
            drawn.need,
            carrying.ink,
            carrying.need,
            carrying.ink,
            self.chain.needs(),
            drawn.ground,
            self.ends
        )?;
        if !self.solvable {
            write!(
                formatter,
                " — no colour of {} serves both; split it into a role for each, \
                 or move the ends apart",
                drawn.ink
            )?;
        }
        Ok(())
    }
}

/// Whether `theme` draws `chain` in order and, if it does, how far its ends
/// stand apart and whether a colour of the middle role serves both pairs.
/// High contrast is not asked: it moves every colour toward its own end.
#[must_use]
pub fn bound(
    theme: &Theme,
    chain: &Chain,
    effect: Option<&crate::appearance::effect::Reading>,
) -> Option<Bound> {
    bound_in(&colours(theme), chain, effect)
}

pub(super) fn bound_in(
    colours: &BTreeMap<String, Color>,
    chain: &Chain,
    effect: Option<&crate::appearance::effect::Reading>,
) -> Option<Bound> {
    let colour = |path: &str| colours.get(path).copied();
    let (ground, middle, top) = (
        colour(chain.drawn.ground)?,
        colour(chain.role())?,
        colour(chain.carrying.ink)?,
    );
    if middle.alpha() != 255 || ground.alpha() != 255 {
        return None;
    }
    let ground_shown = ground.rgb_channels();
    let middle_shown = middle.rgb_channels();
    let top_shown = top.over(middle_shown);
    let (low, mid, high) = (
        super::super::luminance(ground_shown),
        super::super::luminance(middle_shown),
        super::super::luminance(top_shown),
    );
    if !((low < mid && mid < high) || (low > mid && mid > high)) {
        return None;
    }
    let through = |ink: [u8; 3], under: [u8; 3]| {
        let ratio = contrast_ratio(ink, under);
        effect.map_or(ratio, |effect| ratio.min(effect.worst_ratio(ink, under)))
    };
    let ends = through(top_shown, ground_shown);
    let first = chain.drawn.need.ratio().unwrap_or(1.0);
    let second = chain.carrying.need.ratio().unwrap_or(1.0);
    // The theme's own colour, where it serves both, answers the question
    // more finely than a step of grey can.
    if through(middle_shown, ground_shown) + 1e-9 >= first
        && through(top_shown, middle_shown) + 1e-9 >= second
    {
        return Some(Bound {
            chain: *chain,
            ends,
            solvable: true,
        });
    }
    // The greys between the ground and the top, from the ground's end:
    // drawn on the ground they read better the further they go, and the top
    // reads worse on them.
    let lighter = high > low;
    let grey = |step: u8| {
        let level = if lighter { step } else { 255 - step };
        [level; 3]
    };
    let serves_first = |step: u8| through(grey(step), ground_shown) + 1e-9 >= first;
    let serves_second = |step: u8| through(top.over(grey(step)), grey(step)) + 1e-9 >= second;
    let start = if lighter {
        ground_shown.into_iter().max().unwrap_or(0)
    } else {
        255 - ground_shown.into_iter().min().unwrap_or(255)
    };
    let nearest = (start..=255).collect::<Vec<u8>>();
    let first_from = nearest.partition_point(|step| !serves_first(*step));
    let second_to = nearest.partition_point(|step| serves_second(*step));
    Some(Bound {
        chain: *chain,
        ends,
        solvable: first_from < second_to,
    })
}

/// Why a pair could not be measured at all: a path that names no colour, or
/// a see-through ground that does not say what it stands on.
pub fn unmeasurable(theme: &Theme) -> Vec<String> {
    let colours = colours(theme);
    let mut problems = Vec::new();
    for pair in pairs() {
        for path in [Some(pair.ink), Some(pair.ground), pair.under, pair.cue]
            .into_iter()
            .flatten()
        {
            if !colours.contains_key(path) {
                problems.push(format!("{path} names no colour role"));
            }
        }
        if let Some(ground) = colours.get(pair.ground) {
            if ground.alpha() != 255 && pair.under.is_none() {
                problems.push(format!(
                    "{} is see-through: say what it stands on with `.over(..)`",
                    pair.ground
                ));
            }
        }
    }
    problems
}

/// High-contrast shortfalls for an accent-resolved theme — the one rule enforced on every theme
/// (ordinary contrast and distinctness are each theme's design).
/// Daylight themes (daylight) are checked at every step, naming each shortfall with its step.
#[must_use]
pub fn high_contrast_problems(resolved: &Theme) -> Vec<String> {
    let steps = match resolved.daylight_steps() {
        Ok(steps) => steps,
        Err(reason) => return vec![format!("The theme cannot turn with the day: {reason}.")],
    };
    let turns = steps.len() > 1;
    let mut problems = Vec::new();
    for (step, shown) in &steps {
        for shortfall in shortfalls(shown, true) {
            problems.push(if turns {
                format!("At {}: {shortfall}", step.label())
            } else {
                shortfall.to_string()
            });
        }
    }
    problems
}

/// The colour the desktop draws beneath its icons, which a living
/// background replaces ([`Theme::living_background`]).
pub const DESKTOP_GROUND: &str = "shell.desktop_background";

/// Pairs falling short under high contrast off or on; HC off also measures worst-case through any
/// screen effect (scanline/vignette/grain/sweep across all moments and still Reading).
/// HC disables screen effects and living backgrounds; HC off measures desktop-ground pairs against
/// living_background::extremes.
#[must_use]
pub fn shortfalls(theme: &Theme, high_contrast: bool) -> Vec<Shortfall> {
    let colours = colours(theme);
    let colour = |path: &str| colours.get(path).copied();
    let effect = theme
        .effect
        .as_deref()
        .filter(|_| !high_contrast)
        .map(crate::appearance::effect::Reading::of);
    let living = match (&theme.living_background, colour(DESKTOP_GROUND)) {
        (Some(background), Some(desktop)) if !high_contrast => {
            crate::appearance::living_background::extremes(background, desktop)
        }
        _ => Vec::new(),
    };
    let mut found = Vec::new();
    for pair in pairs() {
        let (Some(needed), Some(ink), Some(ground)) =
            (pair.need.ratio(), colour(pair.ink), colour(pair.ground))
        else {
            continue;
        };
        // High contrast forces dark fills to black, so selections rely on text/marks and skip fill
        // contrast checks.
        if high_contrast && pair.need == Need::Selection {
            continue;
        }
        let under = pair.under.and_then(colour);
        let ratio = reached(
            pair,
            ink,
            ground,
            under,
            theme,
            high_contrast,
            effect.as_ref(),
        );
        let ratio = living
            .iter()
            .filter(|_| pair.ground == DESKTOP_GROUND)
            .map(|lived| {
                reached(
                    pair,
                    ink,
                    Color::from_rgb_array(*lived),
                    under,
                    theme,
                    high_contrast,
                    effect.as_ref(),
                )
            })
            .fold(ratio, f64::min);
        if ratio + 1e-9 >= needed {
            continue;
        }
        // A cued selection that cannot stand apart by its fill is told apart
        // by its cue, which then has to stand apart from the ground itself.
        if let Some((path, cue)) = pair.cue.and_then(|path| Some((path, colour(path)?))) {
            let edge = Pair::mark(path, pair.ground);
            let cued = reached(
                &edge,
                cue,
                ground,
                under,
                theme,
                high_contrast,
                effect.as_ref(),
            );
            if cued + 1e-9 >= MARK {
                continue;
            }
        }
        found.push(Shortfall {
            pair: *pair,
            ratio,
            high_contrast,
            chain: None,
        });
    }
    if !high_contrast {
        for shortfall in &mut found {
            shortfall.chain = chains()
                .iter()
                .filter(|chain| chain.drawn == shortfall.pair || chain.carrying == shortfall.pair)
                .filter_map(|chain| bound_in(&colours, chain, effect.as_ref()))
                .min_by(|one, other| {
                    (one.solvable, one.ends / one.chain.needs())
                        .partial_cmp(&(other.solvable, other.ends / other.chain.needs()))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
        }
    }
    found
}

pub(super) fn ratio_of(
    pair: &Pair,
    colours: &BTreeMap<String, Color>,
    theme: &Theme,
    high_contrast: bool,
    effect: Option<&crate::appearance::effect::Reading>,
) -> Option<f64> {
    let colour = |path: &str| colours.get(path).copied();
    Some(reached(
        pair,
        colour(pair.ink)?,
        colour(pair.ground)?,
        pair.under.and_then(colour),
        theme,
        high_contrast,
        effect,
    ))
}

fn measured(
    pair: &Pair,
    ink: Color,
    ground: Color,
    under: Option<Color>,
    theme: &Theme,
    high_contrast: bool,
) -> f64 {
    let (drawn, surface) = presented(pair, ink, ground, under, theme, high_contrast);
    contrast_ratio(drawn, surface)
}

/// The ratio `ink` on `ground` reaches as the pair draws it and, where the
/// theme lays a screen effect, through `effect` at its worst: the lower.
fn reached(
    pair: &Pair,
    ink: Color,
    ground: Color,
    under: Option<Color>,
    theme: &Theme,
    high_contrast: bool,
    effect: Option<&crate::appearance::effect::Reading>,
) -> f64 {
    let (drawn, surface) = presented(pair, ink, ground, under, theme, high_contrast);
    let ratio = contrast_ratio(drawn, surface);
    effect.map_or(ratio, |effect| {
        ratio.min(effect.worst_ratio(drawn, surface))
    })
}

/// What `ink` and `ground` show as the pair draws them: the ink laid over
/// its surface, and the surface.
fn presented(
    pair: &Pair,
    ink: Color,
    ground: Color,
    under: Option<Color>,
    theme: &Theme,
    high_contrast: bool,
) -> ([u8; 3], [u8; 3]) {
    let present = |colour: Color, as_ink: Ink| {
        if high_contrast && pair.shown != Shown::Kept {
            Color::from_rgba_array(contrasted_in(colour.to_rgba(), as_ink, theme.scheme))
        } else {
            colour
        }
    };
    let (ink_shown, ground_shown) = pair.inks();
    let under = under.map(|under| present(under, Ink::Fill));
    let surface = present(ground, ground_shown).standing_on(under, theme.scheme);
    let drawn = present(ink, ink_shown).over(surface);
    (drawn, surface)
}

/// The ratio `pair` reaches in `theme` with each role's colour passed
/// through `recolour` first: what [`shortfalls`] measures, for the walk over
/// every accent a person can choose.
#[cfg(test)]
pub(crate) fn pair_ratio_with(
    pair: &Pair,
    colours: &BTreeMap<String, Color>,
    recolour: impl Fn(&str, Color) -> Color,
    theme: &Theme,
) -> Option<f64> {
    let colour = |path: &str| colours.get(path).map(|found| recolour(path, *found));
    let (ink, ground) = (colour(pair.ink)?, colour(pair.ground)?);
    Some(measured(
        pair,
        ink,
        ground,
        pair.under.and_then(colour),
        theme,
        false,
    ))
}

/// How far apart two colours are in CIELAB (ΔE*ab).
#[must_use]
pub fn distance(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (a, b) = (lab(a), lab(b));
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// An sRGB colour in CIELAB, under the D65 white sRGB is defined for.
fn lab(rgb: [u8; 3]) -> [f64; 3] {
    let linear = rgb.map(|channel| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    let x =
        (0.412_456_4 * linear[0] + 0.357_576_1 * linear[1] + 0.180_437_5 * linear[2]) / 0.950_47;
    let y = 0.212_672_9 * linear[0] + 0.715_152_2 * linear[1] + 0.072_175 * linear[2];
    let z = (0.019_333_9 * linear[0] + 0.119_192 * linear[1] + 0.950_304_1 * linear[2]) / 1.088_83;
    let f = |t: f64| {
        if t > 216.0 / 24_389.0 {
            t.cbrt()
        } else {
            (24_389.0 / 27.0 * t + 16.0) / 116.0
        }
    };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// Every pair of a family's status colours, and each against its accent,
/// that stand closer than [`STATUS_DISTANCE`] in `theme`: the two paths and
/// how far apart they are.
#[must_use]
pub fn indistinct_statuses(theme: &Theme) -> Vec<(String, String, f64)> {
    let colours = colours(theme);
    let mut found = Vec::new();
    for status in statuses() {
        let accent = theme
            .accent
            .accent
            .map_or_else(|| status.accent.to_owned(), |_| "accent.accent".to_owned());
        let accent_colour = theme
            .accent
            .accent
            .or_else(|| colours.get(status.accent).copied());
        let named: Vec<(&str, Color)> = [status.warning, status.error, status.success]
            .into_iter()
            .flatten()
            .filter_map(|path| Some((path, *colours.get(path)?)))
            .collect();
        for (index, (path, colour)) in named.iter().enumerate() {
            for (other, other_colour) in &named[index + 1..] {
                let apart = distance(colour.rgb_channels(), other_colour.rgb_channels());
                if apart < STATUS_DISTANCE {
                    found.push(((*path).to_owned(), (*other).to_owned(), apart));
                }
            }
            if let Some(accent_colour) = accent_colour {
                let apart = distance(colour.rgb_channels(), accent_colour.rgb_channels());
                if apart < STATUS_DISTANCE {
                    found.push(((*path).to_owned(), accent.clone(), apart));
                }
            }
        }
    }
    found
}

/// Every two colours of a [`Distinct`] set that stand closer than
/// [`STATUS_DISTANCE`] in `theme`: the set's meaning, the two paths and how
/// far apart they are.
#[must_use]
pub fn indistinct_sets(theme: &Theme) -> Vec<(&'static str, String, String, f64)> {
    let colours = colours(theme);
    let mut found = Vec::new();
    for set in distinct_sets() {
        let named: Vec<(&str, Color)> = set
            .roles
            .iter()
            .filter_map(|path| Some((*path, *colours.get(*path)?)))
            .collect();
        for (index, (path, colour)) in named.iter().enumerate() {
            for (other, other_colour) in &named[index + 1..] {
                let apart = distance(colour.rgb_channels(), other_colour.rgb_channels());
                if apart < STATUS_DISTANCE {
                    found.push((set.meaning, (*path).to_owned(), (*other).to_owned(), apart));
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pair_group_is_non_empty_and_expands_cartesian_product() {
        assert!(pair_groups().next().is_some());
        for group in pair_groups() {
            assert!(!group.inks.is_empty(), "empty inks in {group:?}");
            assert!(!group.grounds.is_empty(), "empty grounds in {group:?}");
            assert!(
                group.inks.len() * group.grounds.len() > 1,
                "single-pair group belongs in PAIRS: {group:?}"
            );
            let unique_inks: std::collections::BTreeSet<&str> =
                group.inks.iter().copied().collect();
            assert_eq!(
                unique_inks.len(),
                group.inks.len(),
                "duplicate ink in {group:?}"
            );
            let unique_grounds: std::collections::BTreeSet<&str> =
                group.grounds.iter().copied().collect();
            assert_eq!(
                unique_grounds.len(),
                group.grounds.len(),
                "duplicate ground in {group:?}"
            );
        }
        let mut out = Vec::new();
        PairGroup::selection(&["a", "b"], &["x", "y"])
            .over("u")
            .shown(Shown::Glyph)
            .cued("c")
            .expand(&mut out);
        assert_eq!(
            out,
            vec![
                Pair::selection("a", "x")
                    .over("u")
                    .shown(Shown::Glyph)
                    .cued("c"),
                Pair::selection("a", "y")
                    .over("u")
                    .shown(Shown::Glyph)
                    .cued("c"),
                Pair::selection("b", "x")
                    .over("u")
                    .shown(Shown::Glyph)
                    .cued("c"),
                Pair::selection("b", "y")
                    .over("u")
                    .shown(Shown::Glyph)
                    .cued("c"),
            ]
        );
    }
}
