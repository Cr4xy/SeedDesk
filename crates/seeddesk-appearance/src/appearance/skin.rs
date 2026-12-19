//! One painter per [`Kind`] across surfaces using [`Painter`], [`State`], and surface-populated
//! [`Look`]. [`Kind::variant_for`] resolves theme `skins` (if built), else [`Look::house`], else
//! [`STANDARD`]; explicitly naming standard overrides any house variant.

pub use super::theme::skins::STANDARD;
use super::theme::{Color, Theme};

/// Square raised face lit top/left and shaded bottom/right, with fields and panels sunk inversely
/// (classic Windows-style bevel).
pub const BEVELLED: &str = "bevelled";

mod bevelled;
mod controls;
mod covers;
pub mod geometry;
mod mutator;
mod painter;
pub mod reaction;
#[cfg(test)]
mod reaction_tests;
mod recording;
mod surfaces;
#[cfg(test)]
mod tests;
mod vitrail;
mod windows;
mod woven;

pub use controls::{
    button, button_inside, check_box, field, progress, progress_parts, scrollbar, slider,
    slider_handle, slider_track, switch, tab, APPLICATIONS_SCROLL_TRACK_RADIUS, CHECK_MARK_INSET,
    SWITCH_KNOB_INSET,
};
pub use covers::{capture_outline, curtain, frame_bands, veil};
pub use mutator::SWITCH_KNOB_INSET as MUTATOR_SWITCH_KNOB_INSET;
pub use painter::{
    Align, Area, Corner, Corners, Edge, Fill, Glow, Icon, Image, Painter, Part, Point, Shaped, Text,
};
pub use recording::{Op, Recording};
pub use surfaces::{
    card, chat_bubble, dialog, lock_field, menu_item, menu_marker, menu_panel, menu_separator,
    notification, popup, tooltip, UNREAD_STRIP,
};
pub use windows::{
    bar, bar_button, focus_bands, focus_border, title_art_width, title_bar, title_bar_live,
    title_button, title_readout_width, TitleControl, TitleLive, MAX_TITLE_ACTIVITY,
};

/// The variant that draws a ring or a frame as its four corners alone, each
/// an angle of two short arms: the brackets a sight or a viewfinder marks
/// out what it is trained on with.
pub const BRACKETS: &str = "brackets";

/// The variant that draws a filled length as a row of separate blocks,
/// like a meter built of lamps.
pub const SEGMENTED: &str = "segmented";

/// The variant that lays a veil down and then lays it again over every few
/// rows of it, so the dim is striped like a cathode-ray screen's.
pub const SCANLINES: &str = "scanlines";

/// The variant that lays a veil down as frosted glass: what it stands over
/// blurred by its look's blur ([`Look::blur`]), under its dim.
pub const FROSTED: &str = "frosted";

/// The variant that rules a curtain into squares in its look's mark colour
/// over its opaque face.
pub const GRID: &str = "grid";

/// Instrument-panel title bar with status lamp, window code, activity trace, focus light sweep
/// across the bar, and corner-bracketed hovered title buttons.
pub const READOUT: &str = "readout";

/// The variant that draws a title bar as a strip of masking tape stuck
/// across the top of the window, its ends torn.
pub const TAPE: &str = "tape";

/// The variant that draws a title bar as polished wood, grain and all, on a
/// walnut trim, the bar of the window holding the keyboard lit warm from
/// below like a lamp-lit sideboard.
pub const WALNUT: &str = "walnut";

/// Dark Urushi lacquer title bar with gold-leaf seam and branching kintsugi ticks along the foot;
/// focused bar glows warm upward and hovered buttons get gold hairlines.
pub const KINTSUGI: &str = "kintsugi";

/// Leaded cathedral stained-glass chrome across bars, buttons, tabs, meters, cards, dialogs, menus,
/// notifications, focus mounts, and lock curtains.
pub const VITRAIL: &str = "vitrail";

/// Parallel lockstitch seams and a contrasting woven binding on outer edges.
pub const WOVEN: &str = "woven";

/// Concentric waves at opposite corners of a curtain or under a title bar sun.
pub const SEIGAIHA: &str = "seigaiha";

/// A leaf silhouette, rounded along one diagonal and pointed on the other.
pub const LOTUS: &str = "lotus";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Button,
    Field,
    CheckBox,
    Switch,
    Slider,
    Tab,
    Scrollbar,
    Progress,
    MenuPanel,
    MenuItem,
    Dialog,
    Tooltip,
    Card,
    TitleBar,
    TitleButton,
    FocusBorder,
    Bar,
    BarButton,
    Notification,
    Popup,
    LockField,
    ChatBubble,
    Veil,
    Curtain,
    CaptureOutline,
}

impl Kind {
    /// Every kind, in the order the theme guide lists them.
    pub const ALL: [Self; 25] = [
        Self::Button,
        Self::Field,
        Self::CheckBox,
        Self::Switch,
        Self::Slider,
        Self::Tab,
        Self::Scrollbar,
        Self::Progress,
        Self::MenuPanel,
        Self::MenuItem,
        Self::Dialog,
        Self::Tooltip,
        Self::Card,
        Self::TitleBar,
        Self::TitleButton,
        Self::FocusBorder,
        Self::Bar,
        Self::BarButton,
        Self::Notification,
        Self::Popup,
        Self::LockField,
        Self::ChatBubble,
        Self::Veil,
        Self::Curtain,
        Self::CaptureOutline,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::Field => "field",
            Self::CheckBox => "check_box",
            Self::Switch => "switch",
            Self::Slider => "slider",
            Self::Tab => "tab",
            Self::Scrollbar => "scrollbar",
            Self::Progress => "progress",
            Self::MenuPanel => "menu_panel",
            Self::MenuItem => "menu_item",
            Self::Dialog => "dialog",
            Self::Tooltip => "tooltip",
            Self::Card => "card",
            Self::TitleBar => "title_bar",
            Self::TitleButton => "title_button",
            Self::FocusBorder => "focus_border",
            Self::Bar => "bar",
            Self::BarButton => "bar_button",
            Self::Notification => "notification",
            Self::Popup => "popup",
            Self::LockField => "lock_field",
            Self::ChatBubble => "chat_bubble",
            Self::Veil => "veil",
            Self::Curtain => "curtain",
            Self::CaptureOutline => "capture_outline",
        }
    }

    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// The variants this build's painter for this kind draws, standard
    /// first.
    #[must_use]
    pub const fn variants(self) -> &'static [&'static str] {
        match self {
            Self::Button => &[STANDARD, BEVELLED, LOTUS, VITRAIL, WOVEN],
            Self::ChatBubble => &[STANDARD, LOTUS, VITRAIL],
            Self::Field | Self::Tab | Self::MenuPanel | Self::Card => {
                &[STANDARD, BEVELLED, VITRAIL, WOVEN]
            }
            Self::Scrollbar | Self::Dialog | Self::Tooltip => &[STANDARD, BEVELLED, VITRAIL],
            Self::FocusBorder | Self::CaptureOutline => &[STANDARD, BRACKETS, VITRAIL],
            Self::Progress => &[STANDARD, SEGMENTED, VITRAIL],
            Self::Veil => &[STANDARD, SCANLINES, FROSTED],
            Self::Curtain => &[STANDARD, GRID, SEIGAIHA, VITRAIL],
            Self::TitleBar => &[
                STANDARD, READOUT, TAPE, WALNUT, KINTSUGI, SEIGAIHA, VITRAIL, WOVEN,
            ],
            Self::TitleButton => &[STANDARD, READOUT, KINTSUGI, VITRAIL],
            Self::CheckBox | Self::Switch | Self::Slider | Self::MenuItem | Self::LockField => {
                &[STANDARD, VITRAIL]
            }
            Self::Bar | Self::BarButton | Self::Notification | Self::Popup => {
                &[STANDARD, VITRAIL, WOVEN]
            }
        }
    }

    /// The variant `theme` draws this kind with when its surface has no
    /// house variant of its own: the one its `skins` map names when this
    /// build carries it, and standard otherwise.
    #[must_use]
    pub fn variant(self, theme: &Theme) -> &'static str {
        self.resolve(theme, None)
    }

    /// Resolves variant in precedence: theme `skins` map (if built), else `look.house` (if built),
    /// else standard; shared by all skins so surfaces resolve identically.
    #[must_use]
    pub fn variant_for(self, theme: &Theme, look: &Look) -> &'static str {
        self.resolve(theme, look.house)
    }

    #[must_use]
    pub fn resolve(self, theme: &Theme, house: Option<&str>) -> &'static str {
        let knows = self.variants();
        theme
            .skins
            .chosen(self.name(), knows)
            .or_else(|| house.and_then(|house| knows.iter().copied().find(|known| *known == house)))
            .unwrap_or(STANDARD)
    }
}

/// Surface family whose original pre-skins look [`STANDARD`] draws faithfully (e.g. shell
/// filled-square check box vs. application tick); themed variants draw identically across families.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Shell,
    Widgets,
    Forms,
    Settings,
    Mutator,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct State {
    pub hovered: bool,
    /// It is held down, or what it opens is open under it.
    pub pressed: bool,
    /// It is the chosen one, checked, current or on.
    pub selected: bool,
    pub focused: bool,
    pub disabled: bool,
    pub attention: bool,
    /// It stands for several things that disagree, neither on nor off.
    pub mixed: bool,
}

impl State {
    pub const REST: Self = Self {
        hovered: false,
        pressed: false,
        selected: false,
        focused: false,
        disabled: false,
        attention: false,
        mixed: false,
    };

    #[must_use]
    pub const fn hovered(self, hovered: bool) -> Self {
        Self { hovered, ..self }
    }

    #[must_use]
    pub const fn pressed(self, pressed: bool) -> Self {
        Self { pressed, ..self }
    }

    #[must_use]
    pub const fn selected(self, selected: bool) -> Self {
        Self { selected, ..self }
    }

    #[must_use]
    pub const fn focused(self, focused: bool) -> Self {
        Self { focused, ..self }
    }

    #[must_use]
    pub const fn disabled(self, disabled: bool) -> Self {
        Self { disabled, ..self }
    }

    #[must_use]
    pub const fn attention(self, attention: bool) -> Self {
        Self { attention, ..self }
    }

    #[must_use]
    pub const fn mixed(self, mixed: bool) -> Self {
        Self { mixed, ..self }
    }
}

/// The two tones and the depth of a bevel: the edges facing the light at
/// the top left in `light`, the two facing away from it in `shade`, each
/// `width` logical pixels deep.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bevel {
    pub width: f32,
    pub light: Color,
    pub shade: Color,
}

impl Bevel {
    /// The bevel `theme` lights its controls with: the applications' shared
    /// bevel tones, at their depth for the person's text size. What a
    /// bevelled skin draws a look in that names no bevel of its own.
    #[must_use]
    pub fn of(theme: &Theme) -> Self {
        Self {
            width: super::metric(theme.spacing.widgets.shared_bevel_depth) as f32,
            light: theme.palette.widgets.shared_bevel_light,
            shade: theme.palette.widgets.shared_bevel_shadow,
        }
    }
}

/// Control colours, outline, focus ring, marks, corners, and glow. An unset `rest` lets what lies
/// beneath show; any unset state falls back down via [`Look::face`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub family: Family,
    pub rest: Option<Color>,
    pub hover: Option<Color>,
    pub pressed: Option<Color>,
    pub selected: Option<Color>,
    pub disabled: Option<Color>,
    pub attention: Option<Color>,
    pub edge: Option<Edge>,
    pub focus: Option<Edge>,
    /// What the control's marks, thumbs and filled lengths are drawn in.
    pub mark: Color,
    pub corners: Corners,
    pub glow: Option<Glow>,
    /// The variant the control's own surface draws this kind in when the
    /// theme names none for it ([`Kind::variant_for`]).
    pub house: Option<&'static str>,
    /// The bevel a skin that lights its controls from the top left draws
    /// this control's edges in; [`Bevel::of`] the theme where unset.
    pub bevel: Option<Bevel>,
    /// How far, in logical pixels, a backdrop the control lays down blurs
    /// what it stands over, where a variant lays one down; nothing at zero.
    pub blur: f32,
}

impl Look {
    #[must_use]
    pub const fn new(family: Family) -> Self {
        Self {
            family,
            rest: None,
            hover: None,
            pressed: None,
            selected: None,
            disabled: None,
            attention: None,
            edge: None,
            focus: None,
            mark: Color::TRANSPARENT,
            corners: Corners::SQUARE,
            glow: None,
            house: None,
            bevel: None,
            blur: 0.0,
        }
    }

    #[must_use]
    pub const fn rest(self, color: Color) -> Self {
        Self {
            rest: Some(color),
            ..self
        }
    }

    #[must_use]
    pub const fn hover(self, color: Color) -> Self {
        Self {
            hover: Some(color),
            ..self
        }
    }

    #[must_use]
    pub const fn pressed(self, color: Color) -> Self {
        Self {
            pressed: Some(color),
            ..self
        }
    }

    #[must_use]
    pub const fn selected(self, color: Color) -> Self {
        Self {
            selected: Some(color),
            ..self
        }
    }

    #[must_use]
    pub const fn disabled(self, color: Color) -> Self {
        Self {
            disabled: Some(color),
            ..self
        }
    }

    #[must_use]
    pub const fn attention(self, color: Color) -> Self {
        Self {
            attention: Some(color),
            ..self
        }
    }

    #[must_use]
    pub const fn edge(self, width: i32, color: Color) -> Self {
        Self {
            edge: Some(Edge::new(width as f32, color)),
            ..self
        }
    }

    #[must_use]
    pub const fn focus(self, width: i32, color: Color) -> Self {
        Self {
            focus: Some(Edge::new(width as f32, color)),
            ..self
        }
    }

    #[must_use]
    pub const fn mark(self, color: Color) -> Self {
        Self {
            mark: color,
            ..self
        }
    }

    #[must_use]
    pub const fn corners(self, corners: Corners) -> Self {
        Self { corners, ..self }
    }

    #[must_use]
    pub const fn glow(self, glow: Option<Glow>) -> Self {
        Self { glow, ..self }
    }

    #[must_use]
    pub const fn house(self, variant: &'static str) -> Self {
        Self {
            house: Some(variant),
            ..self
        }
    }

    #[must_use]
    pub const fn bevel(self, bevel: Bevel) -> Self {
        Self {
            bevel: Some(bevel),
            ..self
        }
    }

    #[must_use]
    pub const fn blur(self, blur: f32) -> Self {
        Self { blur, ..self }
    }

    #[must_use]
    pub fn bevel_in(&self, theme: &Theme) -> Bevel {
        self.bevel.unwrap_or_else(|| Bevel::of(theme))
    }

    /// Space outside a themed button outline. A segmented button uses
    /// the same inset to keep its dividers inside the keyboard indicator.
    #[must_use]
    pub fn button_outline_inset(&self, theme: &Theme) -> i32 {
        if Kind::Button.variant(theme) == BEVELLED {
            (self.bevel_in(theme).width as i32).max(1).saturating_add(1)
        } else {
            0
        }
    }

    #[must_use]
    pub fn face(&self, state: State) -> Option<Color> {
        [
            (state.disabled, self.disabled),
            (state.attention, self.attention),
            (state.pressed, self.pressed),
            (state.selected, self.selected),
            (state.hovered, self.hover),
        ]
        .into_iter()
        .find_map(|(applies, face)| face.filter(|_| applies))
        .or(self.rest)
    }

    #[must_use]
    pub fn shaped(&self, area: Area, state: State) -> Option<Shaped> {
        let face = self.face(state);
        if face.is_none() && self.edge.is_none() {
            return None;
        }
        Some(Shaped {
            area,
            corners: self.corners,
            fill: Fill::Solid(face.unwrap_or(Color::TRANSPARENT)),
            edge: self.edge,
            glow: self.glow,
        })
    }
}
