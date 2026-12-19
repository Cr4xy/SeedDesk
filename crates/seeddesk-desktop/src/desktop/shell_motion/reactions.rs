//! Desktop theme reactions (notification personalities and event flourishes) redraw per-frame while
//! active, cost nothing when idle, and drop state across reloads. Suppressed under reduced motion,
//! high contrast, disabled screen effects (`skin::reaction::plays`), or Original.

use super::*;
use seeddesk_ui::appearance::motion::frame_micros;
use seeddesk_ui::appearance::skin::reaction::{self as library, Card, Inks, Line};
use seeddesk_ui::appearance::skin::Corners;
pub(in crate::desktop) use seeddesk_ui::appearance::theme::reactions::DesktopEvent as Happening;
use seeddesk_ui::appearance::theme::reactions::{Personality, Reaction};
use seeddesk_ui::appearance::theme::Color;

/// The most desktop reactions playing at once. A burst of devices or a
/// screenshot of many displays plays the newest; each is short anyway.
const MAX_PLAYING: usize = 8;

struct Playing {
    event: Happening,
    /// Logical-pixel region when event-fixed (e.g. screenshot); `None` anchors to the live UI
    /// element shown for the event (volume panel, battery notice, status area).
    area: Option<Rect>,
    since: u64,
    seed: u64,
}

#[derive(Default)]
struct Reacting {
    /// The notifications standing over the screen at the last composition;
    /// nothing before the first, so a reload plays no personality.
    known_popups: Option<Vec<notifications::NotificationKey>>,
    /// Cards whose personality plays, by when they began to arrive.
    cards: Vec<(notifications::NotificationKey, u64)>,
    playing: Vec<Playing>,
    asked: Vec<(Happening, Option<Rect>)>,
    seeds: u64,
}

thread_local! {
    static REACTING: RefCell<Reacting> = RefCell::new(Reacting::default());
}

fn personality() -> Option<Personality> {
    if !library::plays() {
        return None;
    }
    seeddesk_ui::appearance::theme::with(|theme| theme.reactions.notification.clone())
}

fn reaction_to(event: Happening) -> Option<Reaction> {
    if !library::plays() {
        return None;
    }
    seeddesk_ui::appearance::theme::with(|theme| theme.reactions.desktop.get(event).cloned())
}

/// How long a notification takes to arrive under the theme, which a
/// personality plays after.
fn arrival_micros() -> u64 {
    running(|motion| motion.notification).map_or(0, |reveal| reveal.transition().duration_micros())
}

pub(in crate::desktop) fn react_to(event: Happening, area: Option<Rect>) {
    if reaction_to(event).is_none() {
        return;
    }
    REACTING.with(|reacting| {
        let reacting = &mut *reacting.borrow_mut();
        reacting.asked.push((event, area));
        let excess = reacting.asked.len().saturating_sub(MAX_PLAYING);
        reacting.asked.drain(..excess);
    });
}

pub(super) fn begin_reactions(state: &DesktopState, now: u64) {
    let popups = generation_state(state).notifications.popups.clone();
    let personality = personality();
    let arrival = arrival_micros();
    REACTING.with(|reacting| {
        let reacting = &mut *reacting.borrow_mut();
        if let (Some(known), Some(_)) = (&reacting.known_popups, &personality) {
            for key in &popups {
                if !known.contains(key) && !reacting.cards.iter().any(|(card, _)| card == key) {
                    reacting.cards.push((key.clone(), now));
                }
            }
        }
        reacting.cards.retain(|(key, since)| {
            popups.contains(key)
                && personality.as_ref().is_some_and(|personality| {
                    library::personality_playing(personality, now.saturating_sub(*since), arrival)
                })
        });
        reacting.known_popups = Some(popups);
        for (event, area) in std::mem::take(&mut reacting.asked) {
            reacting.seeds = reacting.seeds.wrapping_add(1);
            reacting.playing.push(Playing {
                event,
                area,
                since: now,
                seed: reacting.seeds,
            });
        }
        reacting.playing.retain(|playing| {
            reaction_to(playing.event).is_some_and(|reaction| {
                library::playing(&reaction, now.saturating_sub(playing.since))
            })
        });
        let excess = reacting.playing.len().saturating_sub(MAX_PLAYING);
        reacting.playing.drain(..excess);
    });
}

/// Plays the notification personality's sound instead of the default `Notification` cue when
/// enabled and returns `true` if handled; critical notifications keep `Warning`.
pub(in crate::desktop) fn play_personality_sound(event: crate::cue::Event) -> bool {
    if event != crate::cue::Event::Notification || !seeddesk_ui::appearance::event_sounds() {
        return false;
    }
    let Some(sound) = seeddesk_ui::appearance::theme::with(|theme| {
        theme
            .reactions
            .notification
            .as_ref()
            .map(|personality| personality.sound.clone())
            .filter(|sound| !sound.is_silent())
    }) else {
        return false;
    };
    // The same slap every time, from the middle of the screen.
    crate::sound::play_theme(
        event.name(),
        sound,
        seeddesk_ui::appearance::theme::sounds::RenderOptions { seed: 0, pan: 0.0 },
    );
    true
}

fn card_since(key: &notifications::NotificationKey) -> Option<u64> {
    REACTING.with(|reacting| {
        reacting
            .borrow()
            .cards
            .iter()
            .find(|(card, _)| card == key)
            .map(|(_, since)| *since)
    })
}

fn card_lines(record: &NotificationRecord, layout: &NotificationCardLayout) -> Vec<Line> {
    let set = |font: ShellFont, x: i32, y: i32, room: i32, width: i32| Line {
        area: area(Rect {
            x,
            y,
            width: room,
            height: font.line_height,
        }),
        width: width.clamp(0, room),
    };
    let mut lines = Vec::new();
    for (font, words, place) in [
        (detail_font(), notification_app_label(record), layout.app),
        (
            body_font(),
            record.notification.summary.clone(),
            layout.summary,
        ),
    ] {
        let shown = fitted_text(font, &words, place.width);
        if !shown.is_empty() {
            lines.push(set(
                font,
                place.x,
                place.y,
                place.width,
                text_width(font, &shown),
            ));
        }
    }
    let font = detail_font();
    let body_lines = usize::try_from(layout.body.height / font.line_height)
        .unwrap_or(0)
        .min(2);
    for (index, row) in shell_text_rows(
        font,
        &record.notification.body,
        layout.body.width,
        body_lines,
    )
    .iter()
    .enumerate()
    {
        lines.push(set(
            font,
            layout.body.x,
            layout.body.y + index as i32 * font.line_height,
            layout.body.width,
            row.line.width.ceil() as i32,
        ));
    }
    lines
}

fn personality_inks() -> Inks {
    Inks {
        accent: ink(focus_border_rgba()),
        ink: ink(text_rgba()),
    }
}

pub(in crate::desktop) fn push_notification_personality_inside(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    key: &notifications::NotificationKey,
    record: &NotificationRecord,
    layout: &NotificationCardLayout,
) {
    if seeddesk_ui::appearance::high_contrast() {
        return;
    }
    let Some(personality) =
        seeddesk_ui::appearance::theme::with(|theme| theme.reactions.notification.clone())
    else {
        return;
    };
    let now = MOTION.with(|motion| motion.borrow().now);
    let arrival = arrival_micros();
    let arriving = card_since(key).is_some_and(|since| now.saturating_sub(since) < arrival);
    let lines = card_lines(record, layout);
    library::personality_inside(
        &mut ScenePainter::solids(elements, grid),
        &personality,
        &Card {
            area: area(layout.panel),
            corners: shell_corners(Rounding::Medium),
            ground: ink(notification_rgba()),
            lines: &lines,
            arrival_micros: arrival,
        },
        personality_inks(),
        arriving,
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::desktop) enum PersonalitySide {
    Under,
    Over,
}

pub(in crate::desktop) fn push_notification_personalities(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    side: PersonalitySide,
) {
    let Some(personality) = personality() else {
        return;
    };
    let now = MOTION.with(|motion| motion.borrow().now);
    let arrival = arrival_micros();
    let generation = generation_state(state);
    let mut soonest: Option<u64> = None;
    for popup in notification_popup_layouts(state) {
        let Some(since) = card_since(&popup.key) else {
            continue;
        };
        let Some(record) = generation.notifications.items.get(popup.record) else {
            continue;
        };
        let elapsed = now.saturating_sub(since);
        if !library::personality_playing(&personality, elapsed, arrival) {
            continue;
        }
        // Nothing plays beside a card the broker is still bringing on; the
        // desktop wakes for the moment it lands.
        let next = arrival
            .checked_sub(elapsed)
            .filter(|left| *left > 0)
            .unwrap_or(frame_micros());
        soonest = Some(soonest.map_or(next, |soonest| soonest.min(next)));
        let lines = card_lines(record, &popup.card);
        let card = Card {
            area: area(popup.card.panel),
            corners: shell_corners(Rounding::Medium),
            ground: ink(notification_rgba()),
            lines: &lines,
            arrival_micros: arrival,
        };
        let mut painter = ScenePainter::solids(elements, OutputGrid::of(state, popup.output))
            .clipped_to(&state.outputs);
        let seed = u64::from(popup.key.id) ^ (since << 16);
        match side {
            PersonalitySide::Under => library::personality_under(
                &mut painter,
                &personality,
                &card,
                personality_inks(),
                elapsed,
                seed,
            ),
            PersonalitySide::Over => library::personality_over(
                &mut painter,
                &personality,
                &card,
                personality_inks(),
                elapsed,
            ),
        }
    }
    if let Some(micros) = soonest {
        MOTION.with(|motion| motion.borrow_mut().redraw_in(micros));
    }
}

fn event_colour(event: Happening) -> Color {
    match event {
        Happening::DeviceConnected => ink(shell_rgba(|palette| palette.status_active)),
        Happening::DeviceRemoved | Happening::Screenshot => ink(focus_border_rgba()),
        Happening::Volume => ink(volume_fill_rgba()),
        Happening::BatteryLow => ink(notification_critical_rgba()),
    }
}

fn reaction_place(state: &DesktopState, playing: &Playing) -> Option<(usize, Rect)> {
    let display_of = |rectangle: Rect| {
        let centre = Point {
            x: f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
            y: f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
        };
        state
            .outputs
            .iter()
            .position(|output| output.contains(centre))
            .or_else(|| (!state.outputs.is_empty()).then_some(0))
    };
    match playing.event {
        Happening::Screenshot => {
            let area = playing.area?;
            Some((display_of(area)?, area))
        }
        Happening::Volume => {
            let notice = generation_state(state).volume?;
            let output = shell_outputs(state).get(notice.output).copied()?;
            Some((notice.output, volume_notice_layout(output, notice)?.panel))
        }
        Happening::BatteryLow => power_notice_rectangle(state),
        Happening::DeviceConnected | Happening::DeviceRemoved => {
            let index = state
                .outputs
                .iter()
                .position(|output| output.contains(state.pointer))
                .unwrap_or(0);
            let output = shell_outputs(state).get(index).copied()?;
            let status = bar_status(output);
            let place = match status.status {
                Some(StatusArea::Group(rectangle) | StatusArea::Overflow(rectangle)) => rectangle,
                None => status.clock.or(output.bar.then(|| bar_rect(output)))?,
            };
            Some((index, place))
        }
    }
}

pub(in crate::desktop) fn has_active_reactions() -> bool {
    REACTING.with(|reacting| !reacting.borrow().playing.is_empty())
}

/// Never drawn over lock/credential prompts or into screenshots.
pub(in crate::desktop) fn push_desktop_reactions(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
) {
    let generation = generation_state(state);
    if generation.locked() || generation.authentication.is_some() {
        return;
    }
    let now = MOTION.with(|motion| motion.borrow().now);
    let mut any = false;
    REACTING.with(|reacting| {
        for playing in &reacting.borrow().playing {
            let Some(reaction) = reaction_to(playing.event) else {
                continue;
            };
            let elapsed = now.saturating_sub(playing.since);
            if !library::playing(&reaction, elapsed) {
                continue;
            }
            any = true;
            let Some((display, place)) = reaction_place(state, playing) else {
                continue;
            };
            let corners = match playing.event {
                Happening::Volume | Happening::BatteryLow => shell_corners(Rounding::Medium),
                Happening::DeviceConnected | Happening::DeviceRemoved | Happening::Screenshot => {
                    Corners::SQUARE
                }
            };
            library::draw(
                &mut ScenePainter::solids(elements, OutputGrid::of(state, display))
                    .clipped_to(&state.outputs),
                &reaction,
                area(place),
                corners,
                elapsed,
                event_colour(playing.event),
                "",
                playing.seed,
            );
        }
    });
    if any {
        MOTION.with(|motion| motion.borrow_mut().redraw_in(frame_micros()));
    }
}

#[cfg(test)]
pub(in crate::desktop) fn reactions_playing() -> usize {
    REACTING.with(|reacting| {
        let reacting = reacting.borrow();
        reacting.playing.len() + reacting.asked.len()
    })
}
