//! Single-pass scene layout shared identically by paint, inspect, and hit testing.
//! All coordinates are surface-local logical pixels; panel boxes are pre-scrolled absolutes, never
//! panel-relative.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::chip::{self, Chip};
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView};
use seeddesk_app_widgets::slider::{self, Slider, SliderStyle};
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style, Words};
use seeddesk_app_widgets::tabs::{self, Part, Placement as TabPlacement, TabStrip, TabStyle};

use crate::pages::sound::app::TestState;
use crate::pages::sound::format;
use crate::pages::sound::hardware::{Offered, Placement};
use crate::pages::sound::host::{Address, World};
use crate::pages::sound::theme;
use crate::service_locale as locale;
use seeddesk_app_services::device_controls::{Control, Kind, Rgb, Value};
use seeddesk_sound::diagnostics::Signal;
use seeddesk_sound::listening::{mono_output, MASTER as MONO_MASTER, OWNER as MONO_OWNER};
use seeddesk_sound::protocol::{
    channels_at, peak, percent_of, Availability, CardInfo, DeviceInfo, RunState, StreamInfo,
};
use seeddesk_sound::{DeviceKind, StreamKind, Subject as ListSubject};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tab {
    Playback,
    Recording,
    #[default]
    Outputs,
    Inputs,
    Cards,
}

impl Tab {
    pub const ALL: [Self; 5] = [
        Self::Playback,
        Self::Recording,
        Self::Outputs,
        Self::Inputs,
        Self::Cards,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Playback => crate::service_locale::text("Playing"),
            Self::Recording => crate::service_locale::text("Listening"),
            Self::Outputs => crate::service_locale::text("Outputs"),
            Self::Inputs => crate::service_locale::text("Inputs"),
            Self::Cards => crate::service_locale::text("Cards"),
        }
    }

    /// The list of the sound server's own description this tab shows, which is
    /// what says whether the server described it in a way this app could read.
    #[must_use]
    pub fn describes(self) -> ListSubject {
        match self {
            Self::Playback => ListSubject::Playback,
            Self::Recording => ListSubject::Recording,
            Self::Outputs => ListSubject::Outputs,
            Self::Inputs => ListSubject::Inputs,
            Self::Cards => ListSubject::Cards,
        }
    }
}

/// Stable identity for a device, stream, card, or hardware control panel.
/// Held by the keyboard cursor instead of a list index so a stopping stream does not shift focus
/// onto another item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Subject {
    Device(DeviceKind, u32),
    Stream(StreamKind, u32),
    Card(u32),
    /// The controls a driver offers for one device, by the window's number
    /// for that device.
    Hardware(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    Red,
    Green,
    Blue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Show(Tab),
    ShowMonitors,
    EventSounds,
    /// The theme's endless background bed, shown only under a theme with one.
    BackgroundSounds,
    /// The theme's keystroke sounds, shown only under a theme with them.
    TypingSounds,
    Reread,
    Mute(Subject),
    Volume(Subject),
    Balance(DeviceKind, u32),
    MakeDefault(DeviceKind, u32),
    Switch(DeviceKind, u32),
    Port {
        kind: DeviceKind,
        index: u32,
        port: String,
    },
    Attach {
        kind: StreamKind,
        index: u32,
        device: u32,
    },
    End(StreamKind, u32),
    Profile {
        card: u32,
        profile: String,
    },
    /// The level of one number a device offers: the device's number and
    /// the control's identifier. Its track runs in the control's own steps.
    HardwareLevel(u32, String),
    HardwareChannel(u32, String, Channel),
    HardwareSet(u32, String, Value),
    /// Asks again for the device changes that failed, from the notice that
    /// says so.
    HardwareRetry,
    TestMicrophone(u32),
    /// Output index and server-reported channel position (not list index).
    TestSpeaker(u32, u8),
    StopTest,
    /// Output index and server-reported channel position (not list index).
    ChannelGain(u32, u8),
    /// Output index and mono state; disabling mono may target the mono sink index directly.
    Mono(u32, bool),
}

impl Target {
    /// The device a target changes a control of, by the window's number.
    pub fn hardware_number(&self) -> Option<u32> {
        match self {
            Self::HardwareLevel(n, _)
            | Self::HardwareChannel(n, _, _)
            | Self::HardwareSet(n, _, _) => Some(*n),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_slider(&self) -> bool {
        matches!(
            self,
            Self::Volume(_)
                | Self::Balance(_, _)
                | Self::ChannelGain(_, _)
                | Self::HardwareLevel(_, _)
                | Self::HardwareChannel(_, _, _)
        )
    }

    #[must_use]
    pub fn is_sound_switch(&self) -> bool {
        matches!(
            self,
            Self::EventSounds | Self::BackgroundSounds | Self::TypingSounds
        )
    }

    #[must_use]
    pub fn is_action_row(&self) -> bool {
        matches!(
            self,
            Self::TestMicrophone(_) | Self::TestSpeaker(..) | Self::StopTest | Self::Mono(..)
        )
    }

    /// Whether this button reports a checked/engaged toggle state in inventory.
    #[must_use]
    pub fn is_toggle(&self) -> bool {
        self.is_sound_switch()
            || matches!(
                self,
                Self::Mute(_)
                    | Self::Switch(..)
                    | Self::ShowMonitors
                    | Self::TestMicrophone(_)
                    | Self::TestSpeaker(..)
            )
    }

    /// Whether this target asks the sound server for something, which only
    /// the server the window is joined to now may be asked. A control left
    /// standing from a server that has gone is drawn, but offers nothing.
    #[must_use]
    pub fn asks_the_sound_server(&self) -> bool {
        matches!(
            self,
            Self::Mute(Subject::Device(..) | Subject::Stream(..))
                | Self::Volume(Subject::Device(..) | Subject::Stream(..))
                | Self::Balance(_, _)
                | Self::MakeDefault(_, _)
                | Self::Switch(_, _)
                | Self::Port { .. }
                | Self::Attach { .. }
                | Self::End(_, _)
                | Self::Profile { .. }
                | Self::TestMicrophone(_)
                | Self::TestSpeaker(_, _)
                | Self::ChannelGain(_, _)
                | Self::Mono(_, _)
        )
    }

    #[must_use]
    pub fn addresses(&self) -> Vec<Address> {
        match self {
            Self::Mute(Subject::Device(kind, index))
            | Self::Volume(Subject::Device(kind, index))
            | Self::Balance(kind, index)
            | Self::MakeDefault(kind, index)
            | Self::Switch(kind, index)
            | Self::Port { kind, index, .. } => vec![Address::Device(*kind, *index)],
            Self::Mute(Subject::Stream(kind, index))
            | Self::Volume(Subject::Stream(kind, index))
            | Self::End(kind, index) => vec![Address::Stream(*kind, *index)],
            Self::Attach {
                kind,
                index,
                device,
            } => vec![
                Address::Stream(*kind, *index),
                Address::Device(kind.device_kind(), *device),
            ],
            Self::Profile { card, .. } => vec![Address::Card(*card)],
            Self::TestMicrophone(index) => vec![Address::Device(DeviceKind::Input, *index)],
            Self::TestSpeaker(index, _) | Self::ChannelGain(index, _) | Self::Mono(index, _) => {
                vec![Address::Device(DeviceKind::Output, *index)]
            }
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Ordinary,
    /// A toggle that is currently on: a muted device, a switched-off one.
    Engaged,
    Danger,
}

impl Look {
    #[must_use]
    pub const fn engaged(on: bool) -> Self {
        if on {
            Self::Engaged
        } else {
            Self::Ordinary
        }
    }

    /// The shared button's look a button of this kind wears: a toggle that is
    /// on stands out as the primary one does.
    #[must_use]
    pub const fn shared(self) -> seeddesk_app_widgets::controls::Look {
        match self {
            Look::Ordinary => seeddesk_app_widgets::controls::Look::Plain,
            Look::Engaged => seeddesk_app_widgets::controls::Look::Primary,
            Look::Danger => seeddesk_app_widgets::controls::Look::Danger,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Title(String),
    Detail(String),
    Caption(String),
    Reading(String),
    Badge {
        text: String,
        colour: u32,
    },
    Button {
        target: Target,
        label: String,
        look: Look,
        enabled: bool,
    },
    /// One of several choices, of which exactly one is currently taken.
    Chip {
        target: Target,
        label: String,
        chosen: bool,
        enabled: bool,
    },
    Slider {
        target: Target,
        /// What this slider is the level of and what it currently reads, in
        /// the words beside it — which is what **Point at...** answers with,
        /// since the track itself carries no writing.
        label: String,
        value: i32,
        maximum: i32,
        /// Where the track carries a mark: the volume the server calls normal,
        /// or the middle of a balance.
        mark: Option<i32>,
        /// Whether what this slider sets is currently silent, which is drawn
        /// rather than only written beside it.
        muted: bool,
        /// Whether the track fills from `mark` instead of the left edge.
        /// Prevents a centered balance from looking like a half-filled level.
        from_mark: bool,
        enabled: bool,
    },
    Swatch {
        target: Target,
        /// What the colour is called, which is what **Point at...** answers
        /// with, since a square of colour carries no writing.
        label: String,
        /// The colour, as the opaque word a canvas is filled with.
        colour: u32,
        chosen: bool,
    },
    /// What an input is hearing right now, drawn as a bar. It is only ever
    /// read: it shows the sound itself, never a level anybody set.
    Meter {
        /// What the bar shows, in words, which is what **Point at...**
        /// answers with, since the bar itself carries no writing.
        label: String,
        /// The loudest of the latest sound, in thousandths of the bar.
        peak: i32,
        /// The average of the latest sound, in thousandths of the bar.
        rms: i32,
        /// Whether anything louder than silence is being heard.
        live: bool,
    },
}

impl Piece {
    fn identity(&self) -> Option<&Target> {
        match self {
            Self::Button { target, .. }
            | Self::Chip { target, .. }
            | Self::Slider { target, .. }
            | Self::Swatch { target, .. } => Some(target),
            _ => None,
        }
    }
    fn enabled(&self) -> bool {
        match self {
            Self::Button { enabled, .. }
            | Self::Chip { enabled, .. }
            | Self::Slider { enabled, .. } => *enabled,
            Self::Swatch { .. } => true,
            _ => false,
        }
    }

    #[must_use]
    pub fn target(&self) -> Option<&Target> {
        self.enabled().then(|| self.identity()).flatten()
    }

    /// The short machine-readable name **Point at...** answers with.
    #[must_use]
    pub fn role(&self) -> &'static str {
        match self {
            Self::Title(_) => "heading",
            Self::Detail(_) => "text",
            Self::Caption(_) => "label",
            Self::Reading(_) => "value",
            Self::Badge { .. } => "status",
            Self::Button { target, .. } if target.is_sound_switch() => {
                seeddesk_app_widgets::switch::ROLE
            }
            Self::Button { .. } => "button",
            Self::Chip { .. } => seeddesk_app_widgets::choice::ROLE,
            Self::Swatch { .. } => seeddesk_app_widgets::colour_picker::swatch::ROLE,
            Self::Slider { .. } => slider::ROLE,
            Self::Meter { .. } => "meter",
        }
    }

    fn set_enabled(&mut self, value: bool) {
        match self {
            Self::Button { enabled, .. }
            | Self::Chip { enabled, .. }
            | Self::Slider { enabled, .. } => *enabled = value,
            _ => {}
        }
    }

    fn disable(&mut self) {
        self.set_enabled(false);
    }
}

#[must_use]
pub fn slider(area: Rect, value: i32, maximum: i32) -> Slider {
    Slider::new(
        area,
        slider::Range::new(0.0, f64::from(maximum)).stepped(1.0),
        f64::from(value),
        &SliderStyle::standard(),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub area: Rect,
    pub piece: Piece,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub area: Rect,
    pub subject: Subject,
    /// What the panel is called, which is the first thing **Point at...** says
    /// about anything inside it.
    pub label: String,
    pub is_default: bool,
    /// How wide the captions in front of its rows would have to be for the
    /// widest of them to be read whole, which the window widens every
    /// panel's captions to, within bounds.
    pub caption: i32,
    pub pieces: Vec<Placed>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub window: Rect,
    pub tab: Tab,
    pub toolbar: Rect,
    pub tabs: TabStrip,
    pub chrome: Vec<Placed>,
    /// The area the list is drawn inside and clipped to.
    pub list: Rect,
    pub entries: Vec<Entry>,
    /// How tall the list would be if the window were tall enough for it, and
    /// how much of it the window shows, in the pixels it scrolls by.
    pub extent: Extent,
    /// How far down the list is, after being held inside what there is to
    /// scroll.
    pub scroll: i32,
    /// The list's scrollbar, its thumb standing in from the track, with
    /// nothing to draw or drag while the whole list fits.
    pub bar: seeddesk_app_widgets::scrollbar::Scrollbar,
    pub empty: Option<String>,
    /// The controls drawn without their offer only because what they act on
    /// has gone, which a later placing offers again once it is back.
    pub withheld: Vec<Target>,
    /// A refusal the server sent, on a line of its own above the status line.
    pub notice: Option<StatusLine>,
    pub status: StatusLine,
}

impl Layout {
    pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

    #[must_use]
    pub fn target_at(&self, x: f64, y: f64) -> Option<&Target> {
        if let Some(Part::Tab(index)) = self.tabs.part_at(x, y) {
            return SHOW.get(index);
        }
        for placed in &self.chrome {
            if placed.area.holds(x, y) {
                return placed.piece.target();
            }
        }
        if !self.list.holds(x, y) {
            return None;
        }
        for entry in &self.entries {
            if !entry.area.holds(x, y) {
                continue;
            }
            for placed in &entry.pieces {
                if placed.area.holds(x, y) {
                    return placed.piece.target();
                }
            }
            return None;
        }
        None
    }

    pub fn all_pieces(&self) -> impl Iterator<Item = &Placed> {
        self.chrome
            .iter()
            .chain(self.entries.iter().flat_map(|entry| entry.pieces.iter()))
    }

    /// The box of an offered target. A disabled piece still draws, but
    /// offers no action to keyboard input or to a pointing test.
    #[cfg(test)]
    #[must_use]
    pub fn area_of(&self, target: &Target) -> Option<Rect> {
        if let Some(index) = SHOW.iter().position(|show| show == target) {
            return self.tabs.slot(index).map(|slot| slot.visible);
        }
        self.all_pieces()
            .find(|placed| placed.piece.target() == Some(target))
            .map(|placed| placed.area)
    }

    #[must_use]
    pub fn slider_of(&self, target: &Target) -> Option<Slider> {
        self.all_pieces().find_map(|placed| match &placed.piece {
            Piece::Slider {
                target: placed_target,
                value,
                maximum,
                ..
            } if placed_target == target => Some(slider(placed.area, *value, *maximum)),
            _ => None,
        })
    }

    #[must_use]
    pub fn entry(&self, subject: Subject) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.subject == subject)
    }
}

pub struct View<'a> {
    pub protected: Option<&'a Layout>,
    pub world: &'a World,
    /// Every device a driver offers controls for, each beside what the
    /// sound server made of its card.
    pub hardware: &'a [Placement],
    pub width: i32,
    pub height: i32,
    pub tab: Tab,
    pub show_monitors: bool,
    pub event_sounds_busy: bool,
    /// How far down the list the window was last scrolled, which the
    /// placing holds inside what there is to scroll.
    pub scroll: ScrollView,
    pub notice: Option<&'a str>,
    /// Whether the notice is a failed device change that Retry asks for
    /// again, offered at the notice's right-hand end.
    pub retry: bool,
    /// Why there is nothing to show, when there is no sound server.
    pub trouble: Option<&'a str>,
    /// Whether what is shown still belongs to the sound server the window is
    /// joined to now. Panels left standing from one that has gone keep their
    /// place under the pointer, but none of their controls offers anything.
    pub authority: bool,
    /// The newest description, while the panels drawn are an older one held
    /// still under the pointer. A control whose resource it no longer holds,
    /// or holds under another identity, is drawn but offers nothing.
    pub latest: Option<&'a World>,
    /// The newest devices the drivers offer, while the panels drawn are an
    /// older one held still under the pointer.
    pub latest_hardware: Option<&'a [Offered]>,
    /// The sound test the window started last, while it still has something
    /// to say.
    pub test: Option<&'a TestState>,
}

/// Where the volume the server calls normal sits on a slider that runs to
/// [`theme::MAXIMUM_PERCENT`].
const NORMAL_MARK: i32 = 100;

/// Minimum caption column width; `caption_width` widens all panels together to the widest caption
/// so controls stay aligned without truncating labels.
const CAPTION_WIDTH: i32 = 96;

/// The most of a panel's inside the captions take, as a fraction of it, so
/// the slider or the choices beside even the longest caption keep most of
/// the line.
const CAPTION_SHARE: i32 = 3;

pub const WINDOW_DEFINITION: WidgetSource = widget_source!(Definition);

/// Shown under the switches while a theme offers typing sounds.
pub const TYPING_SOUNDS_NOTE: &str = "Typing sounds stay quiet on the lock screen and in SeedDesk's own password prompts. Password fields in other programs, such as a website's sign-in, are not recognised, so keys sound there too. Only the kind of key is used, never what you type.";

#[must_use]
pub fn build(view: &View<'_>, text: &Text) -> Layout {
    let window = Rect::new(0, 0, view.width, view.height);
    let (toolbar, rest) = window.split_top(theme::toolbar_height());
    let (rest, status) = rest.split_bottom(Style::document().height);
    let notice_style = theme::notice();
    let (rest, notice_area) = match view.notice {
        Some(_) => rest.split_bottom(notice_style.height),
        None => (rest, Rect::EMPTY),
    };
    // A failed device change is asked for again from the notice that
    // says it failed, at the far end the notice keeps for it.
    let retry_label = crate::service_locale::text("Retry");
    let keep = if view.retry {
        theme::button_width(text, retry_label) + theme::role_gap()
    } else {
        0
    };

    let (events, rest) = rest.split_top(theme::button_height() + theme::role_gap());
    let mut chrome = chrome(toolbar, view, text);
    // A theme with a background bed or keystroke sounds offers a switch for
    // each beside Event sounds, which silences them as well; Original has
    // neither, and shows only Event sounds.
    let personality = seeddesk_ui::appearance::theme::sound_switches();
    let preferences = seeddesk_ui::appearance::current().preferences;
    let mut switches = vec![(
        Target::EventSounds,
        "Event sounds",
        preferences.event_sounds,
        true,
    )];
    if personality.0 {
        switches.push((
            Target::BackgroundSounds,
            "Background sounds",
            preferences.ambient_sounds,
            preferences.event_sounds,
        ));
    }
    if personality.1 {
        switches.push((
            Target::TypingSounds,
            "Typing sounds",
            preferences.typing_sounds,
            preferences.event_sounds,
        ));
    }
    let mut rest = rest;
    if personality.1 {
        let width = events.width - theme::role_gap();
        let size = theme::small_text_size();
        let line = (size * 1.5).ceil() as i32;
        let said = seeddesk_app_drawing::text::wrap(
            text,
            crate::service_locale::text(TYPING_SOUNDS_NOTE),
            width,
            size,
        );
        let (note, below) = rest.split_top(line * said.len() as i32 + theme::role_gap() / 2);
        rest = below;
        for (index, words) in said.into_iter().enumerate() {
            chrome.push(Placed {
                area: Rect::new(
                    note.x + theme::role_gap() / 2,
                    note.y + line * index as i32,
                    width,
                    line,
                ),
                piece: Piece::Detail(words),
            });
        }
    }
    let mut row = events;
    let count = switches.len() as i32;
    for (index, (target, label, on, allowed)) in switches.into_iter().enumerate() {
        let (area, rest) = row.split_left(row.width / (count - index as i32));
        row = rest;
        chrome.push(Placed {
            area: area.inset(theme::role_gap() / 2),
            piece: Piece::Button {
                target,
                label: locale::text(label).into(),
                look: Look::engaged(on),
                enabled: !view.event_sounds_busy && allowed,
            },
        });
    }
    let mut layout = Layout {
        window,
        tab: view.tab,
        toolbar,
        tabs: tabs(toolbar, &chrome, view, text),
        chrome,
        list: rest,
        status: status_line::lay_out(
            text,
            status,
            Line::new(status_words(view)),
            &Style::document(),
        ),
        notice: view.notice.map(|said| {
            status_line::lay_out(
                text,
                notice_area,
                Line::new(Words::trouble(said)).keep(keep),
                &notice_style,
            )
        }),
        ..Layout::default()
    };

    // Two passes: measure widest caption and wrapped list height first, then relayout with clamped
    // scroll.
    let width = rest.width - theme::role_scrollbar_width();
    let narrowest = place(view, text, tall(width), width, 0, CAPTION_WIDTH);
    let caption = caption_width(&narrowest, width);
    let content = if caption == CAPTION_WIDTH {
        bottom(&narrowest)
    } else {
        bottom(&place(view, text, tall(width), width, 0, caption))
    };
    layout.extent = Extent::pixels(content, rest.height);
    layout.scroll = i32::try_from(view.scroll.within(layout.extent)).unwrap_or(0);
    layout.entries = place(view, text, rest, width, layout.scroll, caption);
    if layout.extent.scrolls() {
        let (_, track) = rest.split_right(theme::role_scrollbar_width());
        layout.bar = view.scroll.bar(track, layout.extent).inset(2);
    }
    if let Some(held) = view.protected {
        for entry in &mut layout.entries {
            if let Some(previous) = held.entry(entry.subject) {
                for placed in &mut entry.pieces {
                    if let Some(target) = placed.piece.identity().cloned() {
                        if let Some(previous) = previous
                            .pieces
                            .iter()
                            .find(|p| p.piece.identity() == Some(&target))
                        {
                            let enabled =
                                previous.piece.enabled() || held.withheld.contains(&target);
                            placed.piece.set_enabled(enabled);
                        }
                    }
                }
            }
        }
    }
    // Must run after protected-layout carryover so stale held controls are not re-enabled.
    for placed in layout
        .entries
        .iter_mut()
        .flat_map(|entry| entry.pieces.iter_mut())
    {
        let Some(target) = placed.piece.identity() else {
            continue;
        };
        let gone = target.hardware_number().is_some_and(|number| {
            let shown = view
                .hardware
                .iter()
                .find(|placement| placement.offered.number == number)
                .map(|placement| &placement.offered.key);
            shown.is_none_or(|key| {
                view.latest_hardware.is_some_and(|latest| {
                    !latest
                        .iter()
                        .any(|offered| offered.device.problem.is_none() && offered.key == *key)
                })
            })
        }) || (!view.authority && target.asks_the_sound_server())
            || view.latest.is_some_and(|latest| {
                target
                    .addresses()
                    .into_iter()
                    .any(|address| !view.world.still_names(latest, address))
            });
        if gone && placed.piece.enabled() {
            layout.withheld.push(target.clone());
            placed.piece.disable();
        }
    }
    if let Some(kept) = layout
        .notice
        .as_ref()
        .map(|notice| notice.kept)
        .filter(|kept| !kept.is_empty())
    {
        let height = theme::small_button_height().min(kept.height);
        layout.chrome.push(Placed {
            area: Rect::new(
                kept.x,
                kept.y + (kept.height - height) / 2,
                kept.width - theme::role_gap(),
                height,
            ),
            piece: Piece::Button {
                target: Target::HardwareRetry,
                label: retry_label.to_owned(),
                look: Look::Ordinary,
                enabled: true,
            },
        });
    }
    if layout.entries.is_empty() {
        layout.empty = Some(nothing_to_show(view));
    }
    layout
}

pub const CHROME_DEFINITION: WidgetSource = widget_source!(Definition);

/// What a press on each tab asks for, in the order the tabs stand.
static SHOW: [Target; 5] = [
    Target::Show(Tab::Playback),
    Target::Show(Tab::Recording),
    Target::Show(Tab::Outputs),
    Target::Show(Tab::Inputs),
    Target::Show(Tab::Cards),
];

#[must_use]
pub fn tab_strip(shown: Tab) -> [tabs::Tab<'static>; 5] {
    Tab::ALL.map(|tab| tabs::Tab::new(tab.label()).chosen(tab == shown))
}

#[must_use]
pub fn tab_style() -> TabStyle {
    TabStyle {
        inset: theme::role_gap(),
        ..TabStyle::standard().on(theme::role_chrome())
    }
}

fn tabs(toolbar: Rect, chrome: &[Placed], view: &View<'_>, text: &Text) -> TabStrip {
    let end = chrome
        .iter()
        .filter(|placed| placed.area.y < toolbar.bottom())
        .map(|placed| placed.area.x)
        .min()
        .map_or(toolbar.right(), |x| x - theme::role_gap());
    let area = Rect::new(
        toolbar.x,
        toolbar.y,
        (end - toolbar.x).max(0),
        toolbar.height,
    );
    tabs::lay_out(
        text,
        area,
        &tab_strip(view.tab),
        &tab_style(),
        TabPlacement::default(),
    )
}

fn chrome(toolbar: Rect, view: &View<'_>, text: &Text) -> Vec<Placed> {
    let mut chrome = Vec::new();
    let mut right = toolbar.right() - theme::role_gap();
    for (label, target, look) in [
        (locale::text("Refresh"), Target::Reread, Look::Ordinary),
        (
            locale::text("Monitors"),
            Target::ShowMonitors,
            Look::engaged(view.show_monitors),
        ),
    ] {
        let width = theme::button_width(text, label);
        right -= width;
        chrome.push(Placed {
            area: Rect::new(
                right,
                toolbar.y + (toolbar.height - theme::button_height()) / 2,
                width,
                theme::button_height(),
            ),
            piece: Piece::Button {
                target,
                label: label.to_owned(),
                look,
                enabled: true,
            },
        });
        right -= theme::role_gap();
    }
    chrome
}

/// A list as tall as anything it could hold, to find out how tall it is.
fn tall(width: i32) -> Rect {
    Rect::new(0, 0, width, i32::MAX / 4)
}

fn bottom(entries: &[Entry]) -> i32 {
    entries
        .last()
        .map_or(0, |entry| entry.area.bottom() + theme::role_gap())
}

fn inner_width(width: i32) -> i32 {
    width - theme::role_gap() * 2 - theme::role_padding() * 2
}

fn caption_width(entries: &[Entry], width: i32) -> i32 {
    let widest = entries.iter().map(|entry| entry.caption).max().unwrap_or(0);
    let most = (inner_width(width) / CAPTION_SHARE).max(CAPTION_WIDTH);
    widest.clamp(CAPTION_WIDTH, most)
}

pub const LIST_DEFINITION: WidgetSource = widget_source!(Definition);

fn place(
    view: &View<'_>,
    text: &Text,
    list: Rect,
    width: i32,
    scroll: i32,
    caption: i32,
) -> Vec<Entry> {
    let mut entries = Vec::new();
    let gap = theme::role_gap();
    let mut y = list.y + gap - scroll;
    let panel_width = width - gap * 2;
    let shape = Shape {
        inner: inner_width(width),
        caption,
    };
    let mut push = |make: &dyn Fn(Rect) -> Entry| {
        let entry = make(Rect::new(list.x + gap, y, panel_width, 0));
        y = entry.area.bottom() + gap;
        entries.push(entry);
    };
    match view.tab {
        Tab::Outputs | Tab::Inputs => {
            let kind = if view.tab == Tab::Outputs {
                DeviceKind::Output
            } else {
                DeviceKind::Input
            };
            for device in view.world.devices(kind) {
                if kept_back(kind, device, view.show_monitors) {
                    continue;
                }
                push(&|frame| device_entry(view, text, kind, device, frame, shape));
                // A device's own controls stand right under what the sound
                // server made of its card, so they are found where the person
                // looking for that device already is.
                for placement in view
                    .hardware
                    .iter()
                    .filter(|placement| placement.beside == Some((kind, device.index)))
                {
                    push(&|frame| hardware_entry(view, text, placement, frame, shape));
                }
            }
            // A device the sound server has made nothing of — one whose card
            // is off — is still plugged in, and still has controls.
            if kind == DeviceKind::Input {
                for placement in view
                    .hardware
                    .iter()
                    .filter(|placement| placement.beside.is_none())
                {
                    push(&|frame| hardware_entry(view, text, placement, frame, shape));
                }
            }
        }
        Tab::Playback | Tab::Recording => {
            let kind = if view.tab == Tab::Playback {
                StreamKind::Playback
            } else {
                StreamKind::Recording
            };
            for stream in view.world.streams(kind) {
                push(&|frame| stream_entry(view, text, kind, stream, frame, shape));
            }
        }
        Tab::Cards => {
            for card in &view.world.cards {
                push(&|frame| card_entry(view, text, card, frame, shape));
            }
        }
    }
    entries
}

struct Level<'a> {
    caption: &'a str,
    reading: String,
    target: Target,
    value: i32,
    maximum: i32,
    mark: Option<i32>,
    muted: bool,
    from_mark: bool,
    enabled: bool,
}

impl<'a> Level<'a> {
    fn volume(
        caption: &'a str,
        reading: String,
        target: Target,
        value: i32,
        muted: bool,
        enabled: bool,
    ) -> Self {
        Self {
            caption,
            reading,
            target,
            value,
            maximum: theme::MAXIMUM_PERCENT,
            mark: Some(NORMAL_MARK),
            muted,
            from_mark: false,
            enabled,
        }
    }

    fn plain(
        caption: &'a str,
        reading: String,
        target: Target,
        value: i32,
        maximum: i32,
        enabled: bool,
    ) -> Self {
        Self {
            caption,
            reading,
            target,
            value,
            maximum,
            mark: None,
            muted: false,
            from_mark: false,
            enabled,
        }
    }
}

#[derive(Clone, Copy)]
struct Shape {
    inner: i32,
    caption: i32,
}

pub struct Column<'t> {
    text: &'t Text,
    x: i32,
    y: i32,
    width: i32,
    caption_width: i32,
    /// How wide the captions would have to be for the widest one this panel
    /// holds to be read whole.
    widest: i32,
    pieces: Vec<Placed>,
}

impl<'t> Column<'t> {
    fn in_frame(text: &'t Text, frame: Rect, shape: Shape) -> Self {
        Self {
            text,
            x: frame.x + theme::role_padding(),
            y: frame.y + theme::role_padding(),
            width: shape.inner,
            caption_width: shape.caption,
            widest: 0,
            pieces: Vec::new(),
        }
    }

    /// The words in front of a row, in `area`, which starts the row and is
    /// as wide as every caption in the window. A gap is kept between the
    /// words and whatever the row holds beside them.
    fn caption(&mut self, area: Rect, words: &str) {
        let needs = self.text.measure(words, theme::small_text_size()) + theme::role_gap();
        self.widest = self.widest.max(needs);
        self.add(area, Piece::Caption(words.to_owned()));
    }

    fn line(&mut self, height: i32) -> Rect {
        let area = Rect::new(self.x, self.y, self.width, height);
        self.y += height;
        area
    }

    fn gap(&mut self, amount: i32) {
        self.y += amount;
    }

    fn add(&mut self, area: Rect, piece: Piece) {
        self.pieces.push(Placed { area, piece });
    }

    fn detail(&mut self, text: String) {
        let area = self.line(16);
        self.add(area, Piece::Detail(text));
    }

    pub const HEADING_DEFINITION: WidgetSource = widget_source!(Definition);

    /// Places badges from right to left (known right edge) but inserts them left to right so
    /// reading and **Point at...** order stay left-to-right.
    fn heading(&mut self, text: &Text, title: String, badges: Vec<(String, u32)>) {
        let area = self.line(20);
        let mut right = area.right();
        let mut placed = Vec::new();
        for (label, colour) in badges.into_iter().rev() {
            let width = chip::width(text, &Chip::new(&label), &theme::badge(colour));
            right -= width;
            placed.push(Placed {
                area: Rect::new(right, area.y + 2, width, theme::role_badge_height()),
                piece: Piece::Badge {
                    text: label,
                    colour,
                },
            });
            right -= theme::role_badge_gap();
        }
        let room = (right - area.x - theme::role_gap()).max(0);
        self.pieces.push(Placed {
            area: Rect::new(area.x, area.y, room, area.height),
            piece: Piece::Title(title),
        });
        self.pieces.extend(placed.into_iter().rev());
    }

    pub const SLIDER_DEFINITION: WidgetSource = widget_source!(Definition);

    fn slider(&mut self, level: Level<'_>) {
        let area = self.line(SliderStyle::standard().handle_height + 6);
        let (caption, rest) = area.split_left(self.caption_width);
        let (track, reading) = rest.split_right(theme::reading_width());
        self.caption(caption, level.caption);
        let reading_text = level.reading.clone();
        self.add(
            Rect::new(
                track.x,
                track.y,
                (track.width - theme::role_gap()).max(SliderStyle::standard().handle_width),
                track.height,
            ),
            Piece::Slider {
                target: level.target,
                label: format!("{}, {}", level.caption, level.reading),
                value: level.value,
                maximum: level.maximum,
                mark: level.mark,
                muted: level.muted,
                from_mark: level.from_mark,
                enabled: level.enabled,
            },
        );
        self.add(reading, Piece::Reading(reading_text));
    }

    pub const BUTTON_DEFINITION: WidgetSource = widget_source!(Definition);

    fn buttons(&mut self, text: &Text, buttons: Vec<(String, Target, Look, bool)>) {
        if buttons.is_empty() {
            return;
        }
        let area = self.line(theme::button_height() + 4);
        let mut x = area.x + self.caption_width;
        for (label, target, look, enabled) in buttons {
            let fixed_label = match &target {
                Target::Mute(_) => crate::service_locale::text("Unmute"),
                Target::Switch(..) => crate::service_locale::text("Switch off"),
                _ => &label,
            };
            let width =
                theme::button_width(text, fixed_label).max(theme::button_width(text, &label));
            self.pieces.push(Placed {
                area: Rect::new(x, area.y, width, theme::button_height()),
                piece: Piece::Button {
                    target,
                    label,
                    look,
                    enabled,
                },
            });
            x += width + theme::role_gap();
        }
    }

    fn flow_row(
        &mut self,
        caption: &str,
        item_height: i32,
        caption_offset: i32,
        items: Vec<(i32, Piece)>,
    ) {
        if items.is_empty() {
            return;
        }
        let first = self.y;
        let placed = chip::flow(
            Rect::new(
                self.x + self.caption_width,
                self.y,
                (self.width - self.caption_width).max(0),
                0,
            ),
            items.iter().map(|(width, _)| *width),
            item_height,
            theme::role_chip_gap(),
        );
        let bottom = placed.last().map_or(self.y, |area| area.y) + item_height;
        for ((_, piece), area) in items.into_iter().zip(placed) {
            self.add(area, piece);
        }
        self.caption(
            Rect::new(
                self.x,
                first + caption_offset,
                self.caption_width,
                theme::small_button_height(),
            ),
            caption,
        );
        self.y = bottom + theme::role_chip_gap();
    }

    pub const CHIP_DEFINITION: WidgetSource = widget_source!(Definition);

    fn chips(&mut self, text: &Text, caption: &str, chips: Vec<(String, Target, bool, bool)>) {
        let style = theme::chip();
        let items = chips
            .into_iter()
            .map(|(label, target, chosen, enabled)| {
                // Only the width is of the shortened label: the chip keeps
                // the whole one, which the drawing shortens and a copy takes.
                let shown = text.ellipsize(&label, style.label_size, theme::chip_max_width());
                let width = chip::width(text, &Chip::new(&shown), &style);
                (
                    width,
                    Piece::Chip {
                        target,
                        label,
                        chosen,
                        enabled,
                    },
                )
            })
            .collect();
        self.flow_row(caption, theme::small_button_height(), 0, items);
    }

    pub const SWATCH_DEFINITION: WidgetSource = widget_source!(Definition);

    fn swatches(&mut self, caption: &str, swatches: Vec<(String, Target, u32, bool)>) {
        let items = swatches
            .into_iter()
            .map(|(label, target, colour, chosen)| {
                (
                    theme::swatch_width(),
                    Piece::Swatch {
                        target,
                        label,
                        colour,
                        chosen,
                    },
                )
            })
            .collect();
        self.flow_row(caption, theme::small_button_height(), 0, items);
    }

    pub const ACTION_ROW_DEFINITION: WidgetSource = widget_source!(Definition);

    /// Captioned wrapping row of action buttons; button widths stay fixed across label changes so
    /// repeated presses hit the same spot.
    fn actions(&mut self, text: &Text, caption: &str, buttons: Vec<(String, Target, Look, bool)>) {
        let items = buttons
            .into_iter()
            .map(|(label, target, look, enabled)| {
                let width = theme::button_width(text, &label);
                (
                    width,
                    Piece::Button {
                        target,
                        label,
                        look,
                        enabled,
                    },
                )
            })
            .collect();
        let offset = (theme::button_height() - theme::small_button_height()) / 2;
        self.flow_row(caption, theme::button_height(), offset, items);
    }

    pub const METER_DEFINITION: WidgetSource = widget_source!(Definition);

    fn meter(&mut self, caption: &str, reading: String, signal: Option<Signal>) {
        let area = self.line(SliderStyle::standard().handle_height + 6);
        let (caption_area, rest) = area.split_left(self.caption_width);
        let (track, reading_area) = rest.split_right(theme::meter_reading_width());
        self.caption(caption_area, caption);
        let height = theme::meter_height();
        let bar = Rect::new(
            track.x,
            track.y + (track.height - height) / 2,
            (track.width - theme::role_gap()).max(0),
            height,
        );
        let (peak, rms) = signal.map_or((0, 0), |signal| {
            (
                theme::meter_length(signal.peak),
                theme::meter_length(signal.rms),
            )
        });
        self.add(
            bar,
            Piece::Meter {
                label: format!("{caption}, {reading}"),
                peak,
                rms,
                live: signal.is_some_and(|signal| !theme::is_silence(signal.peak)),
            },
        );
        self.add(reading_area, Piece::Reading(reading));
    }
}

pub const DEVICE_PANEL: WidgetSource = widget_source!(Definition);

/// Counts running streams attached to a device, excluding corked streams (paused programs that
/// still hold a stream open without active audio).
fn attached_streams(view: &View<'_>, kind: DeviceKind, index: u32) -> usize {
    let streams = match kind {
        DeviceKind::Output => &view.world.playback,
        DeviceKind::Input => &view.world.recording,
    };
    streams
        .iter()
        .filter(|stream| stream.device == index && !stream.corked)
        .count()
}

fn plural_count(key: &'static str, count: usize) -> String {
    if count == 1 {
        locale::plural(key, 1, &[("count", "1")])
    } else {
        let formatted = seeddesk_app_services::regional::integer(count);
        locale::plural(key, count as u64, &[("count", &formatted)])
    }
}

/// What a device is doing just now, in a word, where the server says.
fn run_state(kind: DeviceKind, state: RunState) -> Option<&'static str> {
    match (state, kind) {
        (RunState::Running, DeviceKind::Output) => Some(locale::text("Playing")),
        (RunState::Running, DeviceKind::Input) => Some(locale::text("Listening")),
        (RunState::Suspended, _) => Some(locale::text("Off")),
        (RunState::Idle, _) => Some(locale::text("Idle")),
        (RunState::Unknown, _) => None,
    }
}

fn device_entry(
    view: &View<'_>,
    text: &Text,
    kind: DeviceKind,
    device: &DeviceInfo,
    frame: Rect,
    shape: Shape,
) -> Entry {
    let is_default = view.world.is_default(kind, device);
    let loudness = percent_of(peak(&device.volume));
    let mut column = Column::in_frame(text, frame, shape);

    let mut badges = Vec::new();
    if is_default {
        badges.push((
            locale::text("Default").to_owned(),
            theme::role_text_success(),
        ));
    }
    if device.is_monitor() && kind == DeviceKind::Input {
        badges.push((locale::text("Monitor").to_owned(), theme::role_text_muted()));
    }
    if device.muted {
        badges.push((locale::text("Muted").to_owned(), theme::role_text_warning()));
    }
    if let Some(state) = run_state(kind, device.state) {
        badges.push((state.to_owned(), theme::role_text_muted()));
    }
    // Show active stream count directly on the device badge so users arriving from the status bar's
    // mic indicator see recording activity without switching tabs.
    let listening = attached_streams(view, kind, device.index);
    if listening > 0 {
        let key = match kind {
            DeviceKind::Input => "sound.recording.count",
            DeviceKind::Output => "sound.playing.count",
        };
        badges.push((plural_count(key, listening), theme::role_text_success()));
    }
    column.heading(text, device.label().to_owned(), badges);
    column.detail(format::device_detail(device));
    column.gap(4);

    let subject = Subject::Device(kind, device.index);
    let loudness = i32::try_from(loudness).unwrap_or(theme::MAXIMUM_PERCENT);
    column.slider(Level::volume(
        locale::text("Volume"),
        format::percent(loudness),
        Target::Volume(subject),
        loudness,
        device.muted,
        true,
    ));
    if let Some(balance) = balance_of(&device.volume, &device.channel_map) {
        column.slider(Level {
            caption: locale::text("Balance"),
            reading: format::balance(balance),
            target: Target::Balance(kind, device.index),
            value: balance,
            maximum: theme::role_balance_range(),
            mark: Some(theme::role_balance_range() / 2),
            muted: false,
            from_mark: true,
            enabled: true,
        });
    }

    let suspended = device.state == RunState::Suspended;
    column.buttons(
        text,
        vec![
            (
                locale::text(if device.muted { "Unmute" } else { "Mute" }).to_owned(),
                Target::Mute(subject),
                Look::engaged(device.muted),
                true,
            ),
            (
                locale::text("Make default").to_owned(),
                Target::MakeDefault(kind, device.index),
                Look::Ordinary,
                !is_default,
            ),
            (
                locale::text(if suspended { "Switch on" } else { "Switch off" }).to_owned(),
                Target::Switch(kind, device.index),
                Look::engaged(suspended),
                true,
            ),
        ],
    );

    let ports = device
        .ports
        .iter()
        .map(|port| {
            let label = match port.availability {
                Availability::Unplugged => {
                    locale::format("{value} (unplugged)", &[("value", &port_label(port))])
                }
                _ => port_label(port),
            };
            (
                label,
                Target::Port {
                    kind,
                    index: device.index,
                    port: port.name.clone(),
                },
                device.active_port.as_deref() == Some(port.name.as_str()),
                true,
            )
        })
        .collect();
    column.chips(text, locale::text("Connector"), ports);

    match kind {
        DeviceKind::Output => {
            channel_levels(&mut column, device);
            mono_choice(&mut column, view, text, device);
            speaker_test(&mut column, view, text, device);
        }
        // A monitor hears what an output plays; there is no microphone in it
        // to test.
        DeviceKind::Input if device.is_monitor() => {}
        DeviceKind::Input => microphone_test(&mut column, view, text, device),
    }

    finish(
        frame,
        subject,
        device.label().to_owned(),
        is_default,
        column,
    )
}

/// Match slider/meter row height so toggling between meter and status text avoids vertical reflow.
fn words_line(column: &mut Column<'_>, said: String) {
    let area = column.line(SliderStyle::standard().handle_height + 6);
    let (_, rest) = area.split_left(column.caption_width);
    column.add(
        Rect::new(rest.x, rest.y + (rest.height - 16) / 2, rest.width, 16),
        Piece::Detail(said),
    );
}

fn channel_levels(column: &mut Column<'_>, device: &DeviceInfo) {
    if device.channel_map.len() < 2 && device.volume.len() < 2 {
        return;
    }
    if device.channel_map.len() != device.volume.len() {
        words_line(
            column,
            locale::text("The channels of this output cannot be set one by one.").to_owned(),
        );
        return;
    }
    for (offset, (position, volume)) in device.channel_map.iter().zip(&device.volume).enumerate() {
        let caption = format::channel(*position, offset);
        let level = i32::try_from(percent_of(*volume)).unwrap_or(theme::MAXIMUM_PERCENT);
        column.slider(Level::volume(
            &caption,
            format::percent(level),
            Target::ChannelGain(device.index, *position),
            level,
            device.muted,
            true,
        ));
    }
}

/// The output a mono output was made from, by name, when `device` is one
/// SeedDesk made.
fn mono_master<'a>(outputs: &[DeviceInfo], device: &'a DeviceInfo) -> Option<&'a str> {
    device.property(MONO_MASTER).filter(|master| {
        mono_output(outputs, master).is_some_and(|mono| mono.index == device.index)
    })
}

/// Shows stereo/mono state strictly from sound-server truth (never last requested state), and still
/// lets users remove SeedDesk mono outputs whose master disappeared.
fn mono_choice(column: &mut Column<'_>, view: &View<'_>, text: &Text, device: &DeviceInfo) {
    let caption = crate::service_locale::text("Play as");
    if let Some(master) = mono_master(&view.world.outputs, device) {
        let said = match view.world.outputs.iter().find(|other| other.name == master) {
            Some(original) => crate::service_locale::format(
                "Plays {value} in mono.",
                &[("value", original.label())],
            ),
            None => crate::service_locale::text(
                "The output this played in mono has gone. Return to stereo to remove it.",
            )
            .to_owned(),
        };
        words_line(column, said);
        column.actions(
            text,
            caption,
            vec![(
                crate::service_locale::text("Return to stereo").to_owned(),
                Target::Mono(device.index, false),
                Look::Ordinary,
                true,
            )],
        );
        return;
    }
    let stereo = device.channel_map.len() == 2
        && device.channel_map.contains(&1)
        && device.channel_map.contains(&2)
        && device.property(MONO_OWNER).is_none();
    if !stereo {
        return;
    }
    let mono = mono_output(&view.world.outputs, &device.name).is_some();
    column.chips(
        text,
        caption,
        vec![
            (
                crate::service_locale::text("Stereo").to_owned(),
                Target::Mono(device.index, false),
                !mono,
                true,
            ),
            (
                crate::service_locale::text("Mono").to_owned(),
                Target::Mono(device.index, true),
                mono,
                true,
            ),
        ],
    );
}

fn test_of<'a>(view: &View<'a>, kind: DeviceKind, index: u32) -> Option<&'a TestState> {
    view.test
        .filter(|test| test.kind == kind && test.index == index)
}

/// Offers one test-tone button per reported channel and status of the last tone; omits buttons when
/// `channel_map` is empty rather than guessing speakers.
fn speaker_test(column: &mut Column<'_>, view: &View<'_>, text: &Text, device: &DeviceInfo) {
    let test = test_of(view, DeviceKind::Output, device.index);
    let caption = crate::service_locale::text("Test tone");
    if device.channel_map.is_empty() {
        words_line(
            column,
            crate::service_locale::text("This output does not say which speakers it has.")
                .to_owned(),
        );
        return;
    }
    let active = test.is_some_and(|test| test.active);
    let mut buttons: Vec<_> = device
        .channel_map
        .iter()
        .enumerate()
        .map(|(offset, position)| {
            let sounding = active && test.is_some_and(|test| test.position == Some(*position));
            (
                format::channel(*position, offset),
                Target::TestSpeaker(device.index, *position),
                Look::engaged(sounding),
                true,
            )
        })
        .collect();
    if active {
        buttons.push((
            crate::service_locale::text("Stop").to_owned(),
            Target::StopTest,
            Look::Ordinary,
            true,
        ));
    }
    column.actions(text, caption, buttons);
    let channel = test.and_then(|test| test.position).map(|position| {
        let offset = device
            .channel_map
            .iter()
            .position(|at| *at == position)
            .unwrap_or(0);
        format::channel(position, offset)
    });
    let said = match (test, channel) {
        (None, _) => {
            crate::service_locale::text("Plays a short tone on one speaker at a time.").to_owned()
        }
        (Some(test), Some(channel)) if test.active => {
            crate::service_locale::format("Playing a test tone on {value}…", &[("value", &channel)])
        }
        (Some(test), None) if test.active => {
            crate::service_locale::text("Playing a test tone…").to_owned()
        }
        (Some(test), _) if test.failed => {
            crate::service_locale::text("The test tone could not be played.").to_owned()
        }
        (Some(_), Some(channel)) => crate::service_locale::format(
            "The test tone on {value} has played.",
            &[("value", &channel)],
        ),
        (Some(_), None) => crate::service_locale::text("The test tone has played.").to_owned(),
    };
    words_line(column, said);
}

/// A button that listens on an input, and while it listens a bar of what the
/// input actually hears — the sound itself, never the input's volume.
fn microphone_test(column: &mut Column<'_>, view: &View<'_>, text: &Text, device: &DeviceInfo) {
    let test = test_of(view, DeviceKind::Input, device.index);
    let active = test.is_some_and(|test| test.active);
    let mut buttons = vec![(
        locale::text("Test").to_owned(),
        Target::TestMicrophone(device.index),
        Look::engaged(active),
        true,
    )];
    if active {
        buttons.push((
            crate::service_locale::text("Stop").to_owned(),
            Target::StopTest,
            Look::Ordinary,
            true,
        ));
    }
    column.actions(text, crate::service_locale::text("Sound test"), buttons);
    match test {
        Some(test) if test.active => {
            let reading = match test.signal {
                None => crate::service_locale::text("Starting…"),
                Some(signal) if theme::is_silence(signal.peak) => {
                    crate::service_locale::text("Silence")
                }
                Some(_) => crate::service_locale::text("Hearing sound"),
            };
            column.meter(
                crate::service_locale::text("Sound heard"),
                reading.to_owned(),
                test.signal,
            );
        }
        Some(test) if test.failed => words_line(
            column,
            crate::service_locale::text("The test could not finish.").to_owned(),
        ),
        Some(_) => words_line(
            column,
            crate::service_locale::text("The test has ended.").to_owned(),
        ),
        None => words_line(
            column,
            crate::service_locale::text("Press Test to see whether this input hears sound.")
                .to_owned(),
        ),
    }
}

pub const STREAM_PANEL: WidgetSource = widget_source!(Definition);

fn stream_entry(
    view: &View<'_>,
    text: &Text,
    kind: StreamKind,
    stream: &StreamInfo,
    frame: Rect,
    shape: Shape,
) -> Entry {
    let device_kind = kind.device_kind();
    let attached = view.world.device(device_kind, stream.device);
    let mut column = Column::in_frame(text, frame, shape);

    let mut badges = Vec::new();
    if stream.corked {
        badges.push((locale::text("Paused").to_owned(), theme::role_text_muted()));
    }
    if stream.muted {
        badges.push((locale::text("Muted").to_owned(), theme::role_text_warning()));
    }
    let title = format::stream_title(stream);
    column.heading(text, title.clone(), badges);

    let through = match (kind, attached) {
        (StreamKind::Playback, Some(device)) => {
            locale::format("Playing through {value}", &[("value", device.label())])
        }
        (StreamKind::Recording, Some(device)) => {
            locale::format("Listening on {value}", &[("value", device.label())])
        }
        (StreamKind::Playback, None) => {
            locale::text("Playing through a device that has gone").to_owned()
        }
        (StreamKind::Recording, None) => {
            locale::text("Listening on a device that has gone").to_owned()
        }
    };
    let shape = format::sample_spec(stream.sample_spec);
    let detail = if shape.is_empty() {
        through
    } else {
        locale::format(
            "{through} · {shape}",
            &[("through", &through), ("shape", &shape)],
        )
    };
    column.detail(detail);
    column.gap(4);

    let subject = Subject::Stream(kind, stream.index);
    let adjustable = stream.has_volume && stream.volume_writable;
    let loudness = percent_of(peak(&stream.volume));
    let loudness = i32::try_from(loudness).unwrap_or(theme::MAXIMUM_PERCENT);
    column.slider(Level::volume(
        locale::text("Volume"),
        if stream.has_volume {
            format::percent(loudness)
        } else {
            "—".to_owned()
        },
        Target::Volume(subject),
        if stream.has_volume { loudness } else { 0 },
        stream.muted,
        adjustable,
    ));

    column.buttons(
        text,
        vec![
            (
                locale::text(if stream.muted { "Unmute" } else { "Mute" }).to_owned(),
                Target::Mute(subject),
                Look::engaged(stream.muted),
                true,
            ),
            (
                locale::text("End").to_owned(),
                Target::End(kind, stream.index),
                Look::Danger,
                true,
            ),
        ],
    );

    let elsewhere = view
        .world
        .devices(device_kind)
        .iter()
        .filter(|device| {
            // The one a stream is already on is always offered, even when it
            // is a monitor the window is otherwise keeping out of the way.
            device.index == stream.device || !kept_back(device_kind, device, view.show_monitors)
        })
        .map(|device| {
            (
                device.label().to_owned(),
                Target::Attach {
                    kind,
                    index: stream.index,
                    device: device.index,
                },
                device.index == stream.device,
                true,
            )
        })
        .collect();
    column.chips(
        text,
        locale::text(match kind {
            StreamKind::Playback => "Plays through",
            StreamKind::Recording => "Listens on",
        }),
        elsewhere,
    );

    finish(frame, subject, title, false, column)
}

pub const CARD_PANEL: WidgetSource = widget_source!(Definition);

fn card_entry(view: &View<'_>, text: &Text, card: &CardInfo, frame: Rect, shape: Shape) -> Entry {
    let mut column = Column::in_frame(text, frame, shape);
    let title = card.label().to_owned();
    let devices = view
        .world
        .outputs
        .iter()
        .chain(view.world.inputs.iter())
        .filter(|device| device.card == card.index)
        .count();
    column.heading(
        text,
        title.clone(),
        vec![(
            plural_count("device.count", devices),
            theme::role_text_muted(),
        )],
    );
    let mut detail = vec![card.name.clone()];
    if let Some(driver) = &card.driver {
        detail.push(driver.trim_end_matches(".c").to_owned());
    }
    column.detail(detail.join(" · "));
    column.gap(4);

    let profiles = card
        .profiles
        .iter()
        .map(|profile| {
            let label = if profile.description.is_empty() {
                profile.name.clone()
            } else {
                profile.description.clone()
            };
            (
                label,
                Target::Profile {
                    card: card.index,
                    profile: profile.name.clone(),
                },
                card.active_profile.as_deref() == Some(profile.name.as_str()),
                profile.available,
            )
        })
        .collect();
    column.chips(text, locale::text("Arrangement"), profiles);

    finish(frame, Subject::Card(card.index), title, false, column)
}

pub const HARDWARE_PANEL: WidgetSource = widget_source!(Definition);

fn preset_colours() -> [(&'static str, Rgb); 9] {
    [
        (crate::service_locale::text("Red"), Rgb::new(255, 0, 0)),
        (crate::service_locale::text("Orange"), Rgb::new(255, 96, 0)),
        (crate::service_locale::text("Yellow"), Rgb::new(255, 200, 0)),
        (crate::service_locale::text("Green"), Rgb::new(0, 200, 80)),
        (crate::service_locale::text("Cyan"), Rgb::new(0, 200, 255)),
        (crate::service_locale::text("Blue"), Rgb::new(0, 80, 255)),
        (crate::service_locale::text("Purple"), Rgb::new(150, 0, 255)),
        (crate::service_locale::text("Pink"), Rgb::new(255, 0, 128)),
        (
            crate::service_locale::text("White"),
            Rgb::new(255, 255, 255),
        ),
    ]
}

const fn argb(colour: Rgb) -> u32 {
    0xff00_0000 | (colour.red as u32) << 16 | (colour.green as u32) << 8 | colour.blue as u32
}

/// Where a number's track is and how far it runs, in the control's steps.
#[must_use]
pub fn steps(kind: &Kind, value: &Value) -> Option<(i32, i32)> {
    let (
        Kind::Integer {
            minimum,
            maximum,
            step,
            ..
        },
        Value::Integer(value),
    ) = (kind, value)
    else {
        return None;
    };
    let reach =
        |to: i64| i32::try_from((i128::from(to) - i128::from(*minimum)) / i128::from(*step)).ok();
    Some((reach(*value)?, reach(*maximum)?))
}

fn hardware_entry(
    view: &View<'_>,
    text: &Text,
    placement: &Placement,
    frame: Rect,
    shape: Shape,
) -> Entry {
    let offered = &placement.offered;
    let number = offered.number;
    let subject = Subject::Hardware(number);
    let title = offered.device.name.clone();
    let mut column = Column::in_frame(text, frame, shape);
    column.heading(text, title.clone(), Vec::new());
    if let Some(beside) = placement
        .beside
        .and_then(|(kind, index)| view.world.device(kind, index))
        .map(DeviceInfo::label)
    {
        column.detail(locale::format(
            "The device behind {input}",
            &[("input", beside)],
        ));
    }
    column.gap(4);
    if let Some(problem) = &offered.device.problem {
        // A device whose controls cannot be offered says why where they
        // would be, so a person can see that it is there and what stands in
        // the way.
        column.detail(problem.clone());
        return finish(frame, subject, title, false, column);
    }
    for group in &offered.device.groups {
        if !group.label.is_empty() {
            let line = column.line(18);
            column.add(line, Piece::Caption(group.label.clone()));
        }
        for control in &group.controls {
            hardware_control(&mut column, text, number, control);
        }
    }
    finish(frame, subject, title, false, column)
}

fn hardware_control(column: &mut Column<'_>, text: &Text, number: u32, control: &Control) {
    let set = |value: Value| Target::HardwareSet(number, control.id.clone(), value);
    match (&control.kind, &control.value) {
        (Kind::Integer { decimals, unit, .. }, Value::Integer(value)) => {
            let Some((at, maximum)) = steps(&control.kind, &control.value) else {
                return;
            };
            column.slider(Level::plain(
                &control.label,
                format::reading(*value, *decimals, *unit),
                Target::HardwareLevel(number, control.id.clone()),
                at,
                maximum,
                control.enabled,
            ));
        }
        (Kind::Boolean, Value::Boolean(on)) => column.chips(
            text,
            &control.label,
            vec![
                (
                    locale::text("On").to_owned(),
                    set(Value::Boolean(true)),
                    *on,
                    control.enabled,
                ),
                (
                    locale::text("Off").to_owned(),
                    set(Value::Boolean(false)),
                    !*on,
                    control.enabled,
                ),
            ],
        ),
        (Kind::Choice { choices }, Value::Choice(chosen)) => column.chips(
            text,
            &control.label,
            choices
                .iter()
                .map(|choice| {
                    (
                        choice.label.clone(),
                        set(Value::Choice(choice.id.clone())),
                        choice.id == *chosen,
                        control.enabled,
                    )
                })
                .collect(),
        ),
        (Kind::Colour, Value::Colour(colour)) => {
            colour_rows(column, number, control, *colour);
        }
        (Kind::Text, Value::Text(value)) => {
            column.detail(locale::format(
                "{label}: {value}",
                &[("label", &control.label), ("value", value)],
            ));
        }
        // A value its kind cannot hold never passes the channel's check.
        _ => {}
    }
}

/// The colours a person can press, and the three channels of the one the
/// control holds now. A control not offered now shows its channels only.
fn colour_rows(column: &mut Column<'_>, number: u32, control: &Control, colour: Rgb) {
    if control.enabled {
        let swatches = preset_colours()
            .into_iter()
            .map(|(name, preset)| {
                (
                    name.to_owned(),
                    Target::HardwareSet(number, control.id.clone(), Value::Colour(preset)),
                    argb(preset),
                    preset == colour,
                )
            })
            .collect();
        column.swatches(&control.label, swatches);
    }
    for (caption, channel, level) in [
        (locale::text("Red"), Channel::Red, colour.red),
        (locale::text("Green"), Channel::Green, colour.green),
        (locale::text("Blue"), Channel::Blue, colour.blue),
    ] {
        column.slider(Level::plain(
            caption,
            level.to_string(),
            Target::HardwareChannel(number, control.id.clone(), channel),
            i32::from(level),
            i32::from(u8::MAX),
            control.enabled,
        ));
    }
}

fn finish(
    frame: Rect,
    subject: Subject,
    label: String,
    is_default: bool,
    column: Column<'_>,
) -> Entry {
    let height = column.y - frame.y + theme::role_padding();
    Entry {
        area: Rect::new(frame.x, frame.y, frame.width, height),
        subject,
        label,
        is_default,
        caption: column.widest,
        pieces: column.pieces,
    }
}

/// Hides output monitor inputs by default unless `show_monitors` is enabled, so virtual loopback
/// inputs do not crowd out real microphones.
fn kept_back(kind: DeviceKind, device: &DeviceInfo, show_monitors: bool) -> bool {
    kind == DeviceKind::Input && device.is_monitor() && !show_monitors
}

fn port_label(port: &seeddesk_sound::protocol::Port) -> String {
    if port.description.is_empty() {
        port.name.clone()
    } else {
        port.description.clone()
    }
}

/// Computes left/right balance for stereo (channels 1 and 2) as a channel ratio rather than
/// difference, keeping balance invariant across volume levels.
#[must_use]
pub fn balance_of(volume: &[u32], channels: &[u8]) -> Option<i32> {
    if volume.len() != 2 || channels.len() != 2 || channels[0] != 1 || channels[1] != 2 {
        return None;
    }
    let left = u64::from(volume[0]);
    let right = u64::from(volume[1]);
    let loudest = left.max(right);
    if loudest == 0 {
        return Some(theme::role_balance_range() / 2);
    }
    let half = i64::from(theme::role_balance_range()) / 2;
    let quieter = i64::try_from(left.min(right) * u64::try_from(half).unwrap_or(100) / loudest)
        .unwrap_or(half);
    let lean = half - quieter;
    let value = if left >= right {
        half - lean
    } else {
        half + lean
    };
    i32::try_from(value).ok()
}

/// The two channels a balance of `value` asks for, at the volume they are
/// already at.
#[must_use]
pub fn volume_at_balance(volume: &[u32], value: i32) -> Vec<u32> {
    let loudest = peak(volume);
    let half = theme::role_balance_range() / 2;
    let lean = value.clamp(0, theme::role_balance_range()) - half;
    let quieter = u64::from(loudest) * u64::try_from(half - lean.abs()).unwrap_or(0)
        / u64::try_from(half).unwrap_or(1);
    let quieter = u32::try_from(quieter).unwrap_or(loudest);
    if lean <= 0 {
        vec![loudest, quieter]
    } else {
        vec![quieter, loudest]
    }
}

#[must_use]
pub fn volume_at_percent(volume: &[u32], percent: i32) -> Vec<u32> {
    channels_at(volume, u32::try_from(percent.max(0)).unwrap_or(0))
}

fn nothing_to_show(view: &View<'_>) -> String {
    if let Some(trouble) = view.trouble {
        return trouble.to_owned();
    }
    if view.world.unreadable.contains(&view.tab.describes()) {
        return crate::service_locale::format(
            "This sound server described {value} in a way this app could not read.",
            &[("value", view.tab.describes().label())],
        );
    }
    match view.tab {
        Tab::Playback => {
            crate::service_locale::text("Nothing is playing through this machine.").to_owned()
        }
        Tab::Recording => {
            crate::service_locale::text("Nothing is listening to this machine.").to_owned()
        }
        Tab::Outputs => {
            crate::service_locale::text("This machine has nothing to play sound through.")
                .to_owned()
        }
        Tab::Inputs if !view.show_monitors && !view.world.inputs.is_empty() => {
            crate::service_locale::text(
                "Every input here is the monitor of an output. Press Monitors to show them.",
            )
            .to_owned()
        }
        Tab::Inputs => {
            crate::service_locale::text("This machine has nothing to record sound with.").to_owned()
        }
        Tab::Cards => {
            crate::service_locale::text("This machine has no sound card that can be arranged.")
                .to_owned()
        }
    }
}

pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

fn status_words(view: &View<'_>) -> Words {
    if let Some(trouble) = view.trouble {
        return Words::trouble(trouble);
    }
    let Some(server) = view.world.server.as_ref() else {
        return Words::quiet(crate::service_locale::text(
            "Asking the sound server about this machine…",
        ));
    };
    let mut parts = Vec::new();
    let named = format!("{} {}", server.package, server.version);
    parts.push(if server.host.is_empty() {
        named
    } else {
        crate::service_locale::format(
            "{named} on {value}",
            &[
                ("named", &(named).to_string()),
                ("value", &(server.host).to_string()),
            ],
        )
    });
    for (kind, what) in [
        (DeviceKind::Output, crate::service_locale::text("Output")),
        (DeviceKind::Input, crate::service_locale::text("Input")),
    ] {
        let label = view
            .world
            .default_name(kind)
            .and_then(|name| {
                view.world
                    .devices(kind)
                    .iter()
                    .find(|device| device.name == name)
            })
            .map(|device| device.label().to_owned());
        if let Some(label) = label {
            parts.push(crate::service_locale::format(
                "{what}: {label}",
                &[("what", what), ("label", &(label).to_string())],
            ));
        }
    }
    let shape = format::sample_spec(server.sample_spec);
    if !shape.is_empty() {
        parts.push(shape);
    }
    Words::quiet(parts.join("  ·  "))
}

#[cfg(test)]
mod tests {
    use super::{
        argb, balance_of, build, volume_at_balance, volume_at_percent, Channel, Piece, ScrollView,
        Style, Subject, Tab, Target, View, Words,
    };
    use crate::pages::sound::fixture::{
        desk_microphone, machine, machine_with_microphone, MICROPHONE_INPUT, MICROPHONE_NUMBER,
    };
    use crate::pages::sound::hardware::Placement;
    use crate::pages::sound::host::World;
    use crate::pages::sound::theme;
    use seeddesk_app_drawing::text::Text;
    use seeddesk_app_services::device_controls::{Rgb, Value};
    use seeddesk_settings_ui::test_support::rect_centre;
    use seeddesk_sound::wire::NORMAL_VOLUME;
    use seeddesk_sound::{DeviceKind, StreamKind, Subject as ListSubject};

    const WIDTH: i32 = 1100;
    const HEIGHT: i32 = 760;

    fn view<'a>(world: &'a World, hardware: &'a [Placement], tab: Tab) -> View<'a> {
        View {
            protected: None,
            world,
            hardware,
            width: WIDTH,
            height: HEIGHT,
            tab,
            show_monitors: false,
            event_sounds_busy: false,
            scroll: ScrollView::new(),
            notice: None,
            trouble: None,
            authority: true,
            latest: None,
            latest_hardware: None,
            retry: false,
            test: None,
        }
    }

    #[track_caller]
    fn build_view(view: &View<'_>) -> super::Layout {
        let text = Text::new().expect("the compiled-in font");
        build(view, &text)
    }

    fn placed(world: &World, tab: Tab, show_monitors: bool) -> super::Layout {
        placed_with(world, &[], tab, show_monitors)
    }

    fn placed_with(
        world: &World,
        hardware: &[Placement],
        tab: Tab,
        show_monitors: bool,
    ) -> super::Layout {
        build_view(&View {
            show_monitors,
            ..view(world, hardware, tab)
        })
    }

    fn microphone(beside: Option<(DeviceKind, u32)>) -> Placement {
        Placement {
            offered: desk_microphone(),
            beside,
        }
    }

    fn chips(entry: &super::Entry) -> Vec<(String, bool)> {
        entry
            .pieces
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Chip { label, chosen, .. } => Some((label.clone(), *chosen)),
                _ => None,
            })
            .collect()
    }

    fn sliders(entry: &super::Entry) -> Vec<(Target, i32, bool)> {
        entry
            .pieces
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Slider {
                    target,
                    value,
                    enabled,
                    ..
                } => Some((target.clone(), *value, *enabled)),
                _ => None,
            })
            .collect()
    }

    fn swatches(entry: &super::Entry) -> Vec<(String, u32, bool)> {
        entry
            .pieces
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Swatch {
                    label,
                    colour,
                    chosen,
                    ..
                } => Some((label.clone(), *colour, *chosen)),
                _ => None,
            })
            .collect()
    }

    fn details(entry: &super::Entry) -> Vec<String> {
        entry
            .pieces
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Detail(detail) => Some(detail.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_device_s_own_controls_stand_under_the_input_its_card_carries() {
        let world = machine_with_microphone();
        let layout = placed_with(
            &world,
            &[microphone(Some((DeviceKind::Input, MICROPHONE_INPUT)))],
            Tab::Inputs,
            false,
        );
        assert_eq!(
            layout
                .entries
                .iter()
                .map(|entry| entry.label.clone())
                .collect::<Vec<_>>(),
            vec![
                "Built-in Microphone",
                "Desk Microphone Mono",
                "Desk Microphone"
            ]
        );
        let panel = &layout.entries[2];
        assert_eq!(panel.subject, Subject::Hardware(MICROPHONE_NUMBER));
        assert_eq!(
            details(panel),
            vec![
                "The device behind Desk Microphone Mono".to_owned(),
                "Firmware: 2.1".to_owned(),
            ]
        );
        let levels = sliders(panel);
        assert_eq!(
            levels[0],
            (
                Target::HardwareLevel(MICROPHONE_NUMBER, "gain".to_owned()),
                20,
                false
            ),
            "twenty decibels, in steps of one, not offered while the device sets it"
        );
        assert_eq!(
            levels[1],
            (
                Target::HardwareLevel(MICROPHONE_NUMBER, "monitor".to_owned()),
                100,
                true
            )
        );
        let reading = panel.pieces.iter().find_map(|placed| match &placed.piece {
            Piece::Reading(reading) => Some(reading.clone()),
            _ => None,
        });
        assert_eq!(reading.as_deref(), Some("20 dB"));
        let choices = chips(panel);
        assert_eq!(
            choices,
            vec![
                ("On".to_owned(), true),
                ("Off".to_owned(), false),
                ("Steady".to_owned(), true),
                ("Off".to_owned(), false),
            ],
            "a switch is two chips, a choice one chip for each of its values"
        );
        assert!(
            panel
                .pieces
                .iter()
                .any(|placed| placed.piece == Piece::Caption("Ring".to_owned())),
            "a group's label heads its controls"
        );
        assert_eq!(
            placed(&world, Tab::Inputs, false).entries.len(),
            2,
            "with no device offered, the sound server's input stands alone"
        );
    }

    #[test]
    fn a_colour_offers_presets_and_its_three_channels() {
        let world = machine_with_microphone();
        let layout = placed_with(
            &world,
            &[microphone(Some((DeviceKind::Input, MICROPHONE_INPUT)))],
            Tab::Inputs,
            false,
        );
        let panel = &layout.entries[2];
        let colours = swatches(panel);
        let green = colours
            .iter()
            .find(|(label, _, _)| label == "Green")
            .expect("green");
        assert_eq!(green.1, 0xff00_c850);
        assert!(green.2, "which is the colour it holds");
        assert_eq!(
            colours.iter().filter(|(_, _, chosen)| *chosen).count(),
            1,
            "exactly one colour is the chosen one"
        );
        let levels = sliders(panel);
        assert_eq!(levels.len(), 5, "gain, monitor, red, green, blue");
        assert_eq!(
            levels[2].0,
            Target::HardwareChannel(MICROPHONE_NUMBER, "colour".to_owned(), Channel::Red)
        );
        assert_eq!((levels[2].1, levels[4].1), (0, 80));
        let pressed = Target::HardwareSet(
            MICROPHONE_NUMBER,
            "colour".to_owned(),
            Value::Colour(Rgb::new(255, 0, 128)),
        );
        let area = layout.area_of(&pressed).expect("a swatch");
        assert_eq!(
            layout.target_at(f64::from(area.x + 3), f64::from(area.centre_y())),
            Some(&pressed),
            "a swatch is pressed like a chip"
        );
        assert_eq!(argb(Rgb::new(1, 2, 3)), 0xff01_0203);
    }

    #[test]
    fn a_device_with_nothing_beside_it_stands_last_and_one_in_trouble_says_why() {
        let world = machine_with_microphone();
        let mut troubled = microphone(None);
        troubled.offered.number += 1;
        troubled.offered.key.device = "microphone-14".to_owned();
        troubled.offered.device.problem = Some("The microphone does not answer.".to_owned());
        let layout = placed_with(
            &world,
            &[
                microphone(Some((DeviceKind::Input, MICROPHONE_INPUT))),
                troubled,
            ],
            Tab::Inputs,
            false,
        );
        assert_eq!(layout.entries.len(), 4);
        let last = layout.entries.last().expect("a panel");
        assert_eq!(last.label, "Desk Microphone");
        assert!(sliders(last).is_empty(), "nothing is offered");
        assert!(chips(last).is_empty());
        assert_eq!(
            details(last),
            vec!["The microphone does not answer.".to_owned()],
            "a device with nothing beside it is behind nothing"
        );
    }

    #[test]
    fn every_output_gets_a_panel_of_its_own_below_the_bar() {
        let layout = placed(&machine(), Tab::Outputs, false);
        assert_eq!(layout.entries.len(), 2);
        assert_eq!(
            layout.entries[0].subject,
            Subject::Device(DeviceKind::Output, 0)
        );
        assert_eq!(layout.entries[0].label, "Built-in Speakers");
        assert!(layout.entries[0].is_default);
        assert!(!layout.entries[1].is_default);
        assert!(layout.entries[0].area.y >= layout.list.y);
        assert!(
            layout.entries[1].area.y >= layout.entries[0].area.bottom(),
            "one panel under another, never over it"
        );
        assert_eq!(layout.toolbar.height, theme::toolbar_height());
        assert_eq!(layout.status.area.height, Style::document().height);
        assert_eq!(layout.status.area.bottom(), HEIGHT);
        assert_eq!(layout.list.bottom(), layout.status.area.y);
        assert!(layout.empty.is_none());
    }

    #[test]
    fn a_monitor_is_left_out_of_the_inputs_until_it_is_asked_for() {
        let hidden = placed(&machine(), Tab::Inputs, false);
        assert_eq!(hidden.entries.len(), 1, "only the microphone");
        assert_eq!(hidden.entries[0].label, "Built-in Microphone");

        let shown = placed(&machine(), Tab::Inputs, true);
        assert_eq!(shown.entries.len(), 3);
        let monitor = shown
            .entries
            .iter()
            .find(|entry| entry.label.starts_with("Monitor of"))
            .expect("a monitor");
        assert!(badges(monitor).contains(&"Monitor".to_owned()));
    }

    fn badges(entry: &super::Entry) -> Vec<String> {
        entry
            .pieces
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Badge { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn buttons(entry: &super::Entry) -> Vec<String> {
        entry
            .pieces
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Button { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_device_says_what_it_is_doing_and_offers_what_can_be_done_to_it() {
        let layout = placed(&machine(), Tab::Outputs, false);
        let speakers = &layout.entries[0];
        assert_eq!(badges(speakers), vec!["Default", "Playing", "1 playing"]);
        assert_eq!(
            buttons(speakers),
            vec![
                "Mute",
                "Make default",
                "Switch off",
                "Front left",
                "Front right"
            ]
        );
        let screen = &layout.entries[1];
        assert_eq!(badges(screen), vec!["Muted", "Off"]);
        assert_eq!(
            buttons(screen),
            vec![
                "Unmute",
                "Make default",
                "Switch on",
                "Front left",
                "Front right"
            ]
        );
    }

    #[test]
    fn an_input_listens_where_an_output_plays() {
        use super::{run_state, RunState};
        use seeddesk_locale::Language;
        let said = |language| {
            seeddesk_settings_ui::test_support::with_language(language, || {
                [
                    (DeviceKind::Output, RunState::Running),
                    (DeviceKind::Input, RunState::Running),
                    (DeviceKind::Input, RunState::Suspended),
                    (DeviceKind::Output, RunState::Idle),
                    (DeviceKind::Input, RunState::Unknown),
                ]
                .map(|(kind, state)| run_state(kind, state))
            })
        };
        assert_eq!(
            said(Language::English),
            [
                Some("Playing"),
                Some("Listening"),
                Some("Off"),
                Some("Idle"),
                None
            ]
        );
        let german = said(Language::German);
        assert!(german[..4].iter().all(Option::is_some));
        assert_eq!(german[3], Some("Inaktiv"));
        assert_ne!(german, said(Language::English));
    }

    #[test]
    fn a_monitor_offers_no_microphone_test() {
        let world = machine();
        let layout = placed(&world, Tab::Inputs, true);
        let mut seen = [0, 0];
        for input in &world.inputs {
            let entry = layout
                .entries
                .iter()
                .find(|entry| {
                    entry.pieces.iter().any(|placed| {
                        matches!(&placed.piece, Piece::Title(title) if title == input.label())
                    })
                })
                .expect("every input has a panel");
            let tested = entry.pieces.iter().any(|placed| {
                matches!(placed.piece.target(), Some(Target::TestMicrophone(index)) if *index == input.index)
            });
            assert_eq!(tested, !input.is_monitor(), "{}", input.label());
            seen[usize::from(input.is_monitor())] += 1;
        }
        assert!(seen.iter().all(|count| *count > 0), "{seen:?}");
    }

    /// A connector's name too long for its chip is shortened by the drawing
    /// alone: the chip keeps it, and so does a copy.
    #[test]
    fn a_long_connector_name_is_shown_shortened_and_copied_whole() {
        let long = "Digital output on the back of the rack behind the far desk (HDMI)";
        let mut world = machine();
        world.outputs[0].ports[0].description = long.to_owned();
        world.outputs[0].ports[0].availability = super::Availability::Unknown;
        let layout = placed(&world, Tab::Outputs, false);
        let (area, label) = layout.entries[0]
            .pieces
            .iter()
            .find_map(|placed| match &placed.piece {
                Piece::Chip {
                    label,
                    target: Target::Port { .. },
                    ..
                } if label == long => Some((placed.area, label.clone())),
                _ => None,
            })
            .expect("the chip keeps the whole name");
        let text = Text::new().unwrap();
        assert!(area.width < text.measure(long, super::theme::chip().label_size));

        let size = (area.right() + 10, area.bottom() + 10);
        let ((), shown) =
            seeddesk_app_drawing::shown_text::recording(Vec::new(), (1, size), || {
                seeddesk_settings_ui::test_support::Frame::render(size.0, size.1, 1, |canvas| {
                    super::chip::chip(
                        canvas,
                        &text,
                        area,
                        &super::Chip::new(&label),
                        seeddesk_ui::ButtonState::Idle,
                        seeddesk_ui::ButtonState::Idle,
                        &super::theme::chip(),
                    );
                });
            });
        let [line] = shown.lines() else {
            panic!("one line: {:?}", shown.lines());
        };
        assert_ne!(&*line.text, long);
        assert_eq!(line.whole.as_deref(), Some(long));
    }

    #[test]
    fn a_device_with_connectors_offers_one_chip_for_each() {
        let layout = placed(&machine(), Tab::Outputs, false);
        let chips = layout.entries[0]
            .pieces
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Chip {
                    label,
                    chosen,
                    target: target @ Target::Port { .. },
                    ..
                } => Some((label.clone(), *chosen, target.clone())),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].0, "Speakers");
        assert!(
            chips[0].1,
            "the connector the device is on is the chosen one"
        );
        assert_eq!(
            chips[0].2,
            Target::Port {
                kind: DeviceKind::Output,
                index: 0,
                port: "analog-output-speaker".to_owned()
            }
        );
        assert_eq!(chips[1].0, "Headphones (unplugged)");
        assert!(!chips[1].1);
        assert!(
            layout.entries[1].pieces.iter().all(|placed| !matches!(
                placed.piece,
                Piece::Chip {
                    target: Target::Port { .. },
                    ..
                }
            )),
            "a device with no connectors offers no connector choices"
        );
    }

    #[test]
    fn a_stereo_device_offers_a_balance_and_a_mono_one_does_not() {
        let layout = placed(&machine(), Tab::Outputs, false);
        let levels = sliders(&layout.entries[0]);
        assert_eq!(
            levels.len(),
            4,
            "volume, balance and both actual channel gains"
        );
        assert_eq!(
            (levels[0].0.clone(), levels[0].1),
            (Target::Volume(Subject::Device(DeviceKind::Output, 0)), 100)
        );
        assert_eq!(
            (levels[1].0.clone(), levels[1].1),
            (
                Target::Balance(DeviceKind::Output, 0),
                theme::role_balance_range() / 2
            )
        );
        assert_eq!(
            (levels[2].0.clone(), levels[2].1),
            (Target::ChannelGain(0, 1), 100)
        );
        assert_eq!(
            (levels[3].0.clone(), levels[3].1),
            (Target::ChannelGain(0, 2), 100)
        );

        let mut mono = machine();
        mono.outputs[0].channel_map = vec![0];
        mono.outputs[0].volume = vec![NORMAL_VOLUME];
        let layout = placed(&mono, Tab::Outputs, false);
        assert_eq!(
            sliders(&layout.entries[0]).len(),
            1,
            "a mono device has no balance to set"
        );
    }

    #[test]
    fn a_program_says_what_it_is_playing_through_and_where_else_it_could() {
        let layout = placed(&machine(), Tab::Playback, false);
        assert_eq!(layout.entries.len(), 1);
        let entry = &layout.entries[0];
        assert_eq!(entry.subject, Subject::Stream(StreamKind::Playback, 7));
        assert_eq!(entry.label, "Firefox — Ein Lied");
        let detail = details(entry).into_iter().next().expect("a second line");
        assert!(
            detail.starts_with("Playing through Built-in Speakers"),
            "{detail}"
        );
        assert_eq!(chips(entry).len(), 2, "one chip per output it could go to");
        assert_eq!(buttons(entry), vec!["Mute", "End"]);
    }

    #[test]
    fn a_recording_that_may_not_be_set_shows_its_volume_without_offering_it() {
        let layout = placed(&machine(), Tab::Recording, false);
        let entry = &layout.entries[0];
        assert_eq!(entry.label, "Telefon — Anruf");
        assert_eq!(badges(entry), vec!["Paused", "Muted"]);
        let (_, _, enabled) = sliders(entry).into_iter().next().expect("a volume");
        assert!(
            !enabled,
            "a stream whose volume the server will not take is shown, not offered"
        );
        assert_eq!(
            layout.entries[0]
                .pieces
                .iter()
                .find_map(|placed| match &placed.piece {
                    Piece::Slider { target, .. } => placed.piece.target().map(|_| target.clone()),
                    _ => None,
                }),
            None,
            "and a press on it lands on nothing"
        );
    }

    #[test]
    fn a_card_offers_every_arrangement_it_can_be_put_in() {
        let layout = placed(&machine(), Tab::Cards, false);
        assert_eq!(layout.entries.len(), 1);
        let entry = &layout.entries[0];
        assert_eq!(entry.label, "Built-in Audio");
        assert_eq!(badges(entry), vec!["3 devices"]);
        let chips = entry
            .pieces
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Chip {
                    label,
                    chosen,
                    enabled,
                    ..
                } => Some((label.clone(), *chosen, *enabled)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(chips.len(), 3);
        assert_eq!(chips[0], ("Analogue Stereo Duplex".to_owned(), true, true));
        assert_eq!(chips[1], ("Off".to_owned(), false, true));
        assert_eq!(
            chips[2],
            ("Digital Stereo (HDMI) Output".to_owned(), false, false),
            "an arrangement the card cannot be put in is shown but not offered"
        );
    }

    #[test]
    fn the_bar_across_the_top_has_one_tab_per_list_and_marks_the_one_shown() {
        let layout = placed(&machine(), Tab::Cards, false);
        assert_eq!(layout.tabs.slots.len(), Tab::ALL.len());
        let cards = Tab::ALL.iter().position(|tab| *tab == Tab::Cards);
        assert_eq!(
            layout.tabs.chosen, cards,
            "the list shown is the chosen one"
        );
        for (slot, tab) in layout.tabs.slots.iter().zip(Tab::ALL) {
            let (x, y) = slot.label.middle();
            assert_eq!(layout.target_at(x, y), Some(&Target::Show(tab)));
        }
        let toolbar_buttons = layout
            .chrome
            .iter()
            .filter(|placed| placed.area.intersect(layout.toolbar) == placed.area)
            .filter_map(|placed| match &placed.piece {
                Piece::Button { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(toolbar_buttons, vec!["Refresh", "Monitors"]);
        let events = layout
            .area_of(&Target::EventSounds)
            .expect("event sounds switch");
        assert!(events.y >= layout.toolbar.bottom());
        assert!(events.bottom() <= layout.list.y);
        let (x, y) = events.middle();
        assert_eq!(layout.target_at(x, y), Some(&Target::EventSounds));
    }

    #[test]
    fn a_press_lands_on_the_control_it_is_over_and_nowhere_else() {
        let layout = placed(&machine(), Tab::Outputs, false);
        let mute = layout.entries[0]
            .pieces
            .iter()
            .find(|placed| matches!(&placed.piece, Piece::Button { label, .. } if label == "Mute"))
            .expect("a mute button");
        let middle = rect_centre(mute.area);
        assert_eq!(
            layout.target_at(middle.0, middle.1),
            Some(&Target::Mute(Subject::Device(DeviceKind::Output, 0)))
        );
        assert_eq!(
            layout.target_at(f64::from(layout.entries[0].area.x + 2), middle.1),
            None,
            "the panel around a control is not itself a control"
        );
        assert_eq!(layout.target_at(-1.0, -1.0), None);
        assert_eq!(
            layout.area_of(&Target::Mute(Subject::Device(DeviceKind::Output, 0))),
            Some(mute.area)
        );
    }

    #[test]
    fn a_list_longer_than_the_window_is_scrolled_and_never_past_its_end() {
        let world = machine();
        let short = build_view(&View {
            height: 320,
            scroll: ScrollView::at(100_000),
            ..view(&world, &[], Tab::Outputs)
        });
        assert!(short.extent.scrolls());
        assert_eq!(
            usize::try_from(short.scroll).unwrap(),
            short.extent.furthest()
        );
        assert!(short.bar.is_shown());
        assert!(short.bar.thumb.bottom() <= short.list.bottom());

        let tall = placed(&world, Tab::Outputs, false);
        assert_eq!(tall.scroll, 0);
        assert!(
            !tall.bar.is_shown() && tall.bar.track.is_empty(),
            "a list that fits needs nothing to drag"
        );
    }

    #[test]
    fn an_empty_list_says_why_it_is_empty() {
        let quiet = World {
            server: machine().server,
            ..World::default()
        };
        assert_eq!(
            placed(&quiet, Tab::Playback, false).empty.as_deref(),
            Some("Nothing is playing through this machine.")
        );
        assert_eq!(
            placed(&quiet, Tab::Cards, false).empty.as_deref(),
            Some("This machine has no sound card that can be arranged.")
        );

        let only_monitors = World {
            inputs: machine().inputs.into_iter().skip(1).collect(),
            ..quiet.clone()
        };
        assert_eq!(
            placed(&only_monitors, Tab::Inputs, false).empty.as_deref(),
            Some("Every input here is the monitor of an output. Press Monitors to show them.")
        );

        let unreadable = World {
            unreadable: vec![ListSubject::Outputs],
            ..quiet
        };
        let said = placed(&unreadable, Tab::Outputs, false)
            .empty
            .expect("a reason");
        assert!(said.contains("could not read"), "{said}");
        assert!(said.contains("the outputs"), "{said}");
    }

    #[test]
    fn the_line_along_the_bottom_names_the_server_and_the_devices_it_is_using() {
        let layout = placed(&machine(), Tab::Outputs, false);
        let said = &layout.status.line().message;
        assert!(said.text.starts_with("pulseaudio 16.1 on seedhost"));
        assert!(said.text.contains("Output: Built-in Speakers"));
        assert!(said.text.contains("Input: Built-in Microphone"));
        assert!(
            !said.is_trouble(),
            "a server answering is nothing to worry about"
        );

        let empty = World::default();
        let gone = build_view(&View {
            trouble: Some("There is no sound server answering."),
            ..view(&empty, &[], Tab::Outputs)
        });
        assert_eq!(
            gone.status.line().message,
            Words::trouble("There is no sound server answering."),
            "and a server that is not there is said as trouble"
        );
        assert_eq!(
            gone.empty.as_deref(),
            Some("There is no sound server answering.")
        );
    }

    #[test]
    fn a_refusal_stands_between_the_list_and_the_status_line() {
        let world = machine();
        let plain = placed(&world, Tab::Outputs, false);
        let refused = build_view(&View {
            notice: Some("Could not set that volume: the sound server did not allow this."),
            ..view(&world, &[], Tab::Outputs)
        });
        let notice = refused.notice.expect("a notice");
        let said = &notice.line().message;
        assert!(said.text.starts_with("Could not set that volume"));
        assert!(said.is_trouble());
        assert_eq!(notice.area.bottom(), refused.status.area.y);
        assert_eq!(notice.area.y, refused.list.bottom());
        assert_eq!(notice.area.height, theme::notice().height);
        assert!(
            refused.list.height < plain.list.height,
            "the notice takes its room from the list"
        );
        assert!(plain.notice.is_none());
        assert_eq!(
            refused.status, plain.status,
            "and leaves the line along the bottom as it was"
        );
    }

    #[test]
    fn a_balance_reads_as_the_ratio_between_two_channels() {
        assert_eq!(balance_of(&[100, 100], &[1, 2]), Some(100));
        assert_eq!(balance_of(&[100, 0], &[1, 2]), Some(0), "all the way left");
        assert_eq!(
            balance_of(&[0, 100], &[1, 2]),
            Some(200),
            "all the way right"
        );
        assert_eq!(balance_of(&[100, 50], &[1, 2]), Some(50));
        assert_eq!(
            balance_of(&[0, 0], &[1, 2]),
            Some(100),
            "silence leans neither way"
        );
        assert_eq!(
            balance_of(&[100], &[0]),
            None,
            "a mono device has no balance"
        );
        assert_eq!(
            balance_of(&[100, 100, 100], &[1, 2, 7]),
            None,
            "and neither has one with a subwoofer"
        );
    }

    #[test]
    fn setting_a_balance_keeps_the_volume_it_was_at() {
        let even = vec![NORMAL_VOLUME, NORMAL_VOLUME];
        let left = volume_at_balance(&even, 0);
        assert_eq!(left, vec![NORMAL_VOLUME, 0]);
        assert_eq!(balance_of(&left, &[1, 2]), Some(0));
        let right = volume_at_balance(&even, 200);
        assert_eq!(right, vec![0, NORMAL_VOLUME]);
        let centre = volume_at_balance(&left, 100);
        assert_eq!(centre, even);
        assert_eq!(
            seeddesk_sound::protocol::peak(&volume_at_balance(&even, 40)),
            NORMAL_VOLUME,
            "moving the balance never changes how loud the device is"
        );
    }

    #[test]
    fn setting_a_volume_keeps_the_balance_it_was_at() {
        let half_left = vec![NORMAL_VOLUME, NORMAL_VOLUME / 2];
        let quieter = volume_at_percent(&half_left, 50);
        assert_eq!(
            seeddesk_sound::protocol::percent_of(seeddesk_sound::protocol::peak(&quieter)),
            50
        );
        assert_eq!(
            balance_of(&quieter, &[1, 2]),
            balance_of(&half_left, &[1, 2])
        );
    }

    #[test]
    fn every_tab_names_the_list_it_shows_and_the_description_behind_it() {
        let mut described = Vec::new();
        for tab in Tab::ALL {
            assert!(!tab.label().is_empty());
            described.push(tab.describes());
        }
        described.sort_unstable();
        described.dedup();
        assert_eq!(described.len(), Tab::ALL.len());
        assert_eq!(Tab::default(), Tab::Outputs);
    }

    /// The desk microphone beside its input, its first controls named
    /// `labels` as a driver speaking another language might name them.
    fn microphone_named(labels: &[&str]) -> Placement {
        let mut placement = microphone(Some((DeviceKind::Input, MICROPHONE_INPUT)));
        for (control, label) in placement.offered.device.groups[0]
            .controls
            .iter_mut()
            .zip(labels)
        {
            (*label).clone_into(&mut control.label);
        }
        placement
    }

    fn captions(layout: &super::Layout) -> Vec<(String, super::Rect)> {
        layout
            .entries
            .iter()
            .flat_map(|entry| &entry.pieces)
            .filter_map(|placed| match &placed.piece {
                Piece::Caption(words) => Some((words.clone(), placed.area)),
                _ => None,
            })
            .collect()
    }

    fn slider_starts(layout: &super::Layout) -> Vec<i32> {
        let mut starts: Vec<i32> = layout
            .entries
            .iter()
            .flat_map(|entry| &entry.pieces)
            .filter(|placed| matches!(placed.piece, Piece::Slider { .. }))
            .map(|placed| placed.area.x)
            .collect();
        starts.sort_unstable();
        starts.dedup();
        starts
    }

    #[test]
    fn every_caption_is_read_whole_at_the_window_s_first_width_in_english_and_german() {
        use seeddesk_locale::Language;
        let text = Text::new().expect("the compiled-in font");
        let world = machine_with_microphone();
        for (language, labels) in [
            (
                Language::English,
                [
                    "Gain before the converter",
                    "Silenced on the device itself",
                    "Hears its own playback",
                ],
            ),
            (
                Language::German,
                [
                    "Verstärkung vor dem Wandler",
                    "Am Gerät selbst stummgeschaltet",
                    "Eigene Wiedergabe mithören",
                ],
            ),
        ] {
            crate::service_locale::in_language(language, || {
                let hardware = [microphone_named(&labels)];
                let layout = build_view(&View {
                    width: theme::INITIAL_WIDTH,
                    height: theme::INITIAL_HEIGHT,
                    ..view(&world, &hardware, Tab::Inputs)
                });
                let shown = captions(&layout);
                for label in labels {
                    assert!(
                        shown.iter().any(|(words, _)| words == label),
                        "{label:?} is a caption on the tab: {shown:?}"
                    );
                }
                for (words, area) in &shown {
                    assert_eq!(
                        &text.ellipsize(words, theme::small_text_size(), area.width),
                        words,
                        "{language:?}: {words:?} is drawn whole in {area:?}"
                    );
                }
                assert_eq!(
                    slider_starts(&layout).len(),
                    1,
                    "{language:?}: every slider on the tab starts at the same place"
                );
            });
        }
    }

    #[test]
    fn a_caption_longer_than_a_third_of_its_panel_is_shortened_and_the_control_keeps_its_room() {
        let text = Text::new().expect("the compiled-in font");
        let world = machine_with_microphone();
        let endless = "How loud the microphone is before anything else in the machine \
                       has heard it, set on the microphone itself";
        let hardware = [microphone_named(&[endless])];
        let layout = build_view(&view(&world, &hardware, Tab::Inputs));
        let (_, area) = captions(&layout)
            .into_iter()
            .find(|(words, _)| words == endless)
            .expect("the long caption");
        let panel = &layout.entries[2];
        assert!(
            area.width * 3 <= panel.area.width,
            "the captions take at most a third of the panel: {area:?} in {:?}",
            panel.area
        );
        assert_ne!(
            text.ellipsize(endless, theme::small_text_size(), area.width),
            endless,
            "a caption that does not fit is shortened where it is drawn"
        );
        assert_eq!(slider_starts(&layout).len(), 1);
    }
}
