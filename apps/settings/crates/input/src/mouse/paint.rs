//! Draws only into boxes computed by `crate::mouse::layout` without deciding geometry. `Draw`
//! widget sources live here so visual bug reports resolve to this file.

use crate::localization::text as t;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_ui::{ButtonPalette, ButtonState};
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::controls::{self, Look};
use seeddesk_app_widgets::scroll_view::ScrollView;
use seeddesk_app_widgets::scrollbar::{Look as ScrollbarLook, Scrollbar};
use seeddesk_app_widgets::slider::{self, SliderStyle};
use seeddesk_app_widgets::split_pane::SplitStyle;
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style};
use seeddesk_ui::appearance::skin;

use crate::mouse::app::{App, Target};
use crate::mouse::art;
use crate::mouse::geom::Rect;
use crate::mouse::layout::{self, ChoiceCard, Layout};
use crate::mouse::model::{self, Switch, Touchpad, BUTTON_NAMES};
use crate::mouse::service::Kind;
use crate::mouse::theme;
use crate::mouse::widget::WidgetSource;

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);
pub const HEADER_DRAW: WidgetSource = widget_source!(Draw);
pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);
pub const RAIL_DRAW: WidgetSource = widget_source!(Draw);
pub const SPEED_DRAW: WidgetSource = widget_source!(Draw);
pub const SWITCH_DRAW: WidgetSource = widget_source!(Draw);
pub const TOUCHPAD_DRAW: WidgetSource = widget_source!(Draw);
pub const PRACTICE_DRAW: WidgetSource = widget_source!(Draw);
pub const WHEEL_DRAW: WidgetSource = widget_source!(Draw);
pub const SCROLLBAR_DRAW: WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &App) {
    let layout = layout::compute(app);
    canvas.clear(theme::background());
    canvas.fill(layout.header, theme::header());
    canvas.fill(layout.rail.area, theme::rail());
    canvas.fill(
        Rect::new(0, layout.header.bottom(), layout.window.width, 1),
        theme::divider(),
    );

    let mut brush = Brush {
        canvas,
        app,
        layout: &layout,
    };
    if brush.reaches(layout.header) {
        header(&mut brush);
    }
    if brush.reaches(layout.rail.area) {
        rail(&mut brush);
    }
    if app.device().is_some() {
        // Settings can exceed window height at larger session font scales, so drawing is clipped to
        // `layout.settings`.
        brush.clipped(layout.settings, |b| {
            if b.reaches(b.layout.touchpad.area) {
                touchpad(b);
            }
            if b.reaches(b.layout.speed.area) {
                speed(b);
            }
            if b.reaches(b.layout.acceleration.card.area) {
                acceleration(b);
            }
            for entry in &b.layout.switches {
                if b.reaches(entry.card.area) {
                    switch(b, entry.switch, &entry.card);
                }
            }
            if let Some(wheel) = b.layout.wheel.filter(|wheel| b.reaches(wheel.area)) {
                self::wheel(b, &wheel);
            }
            if b.reaches(b.layout.practice.area) {
                practice(b);
            }
        });
        brush.scrollbar(
            layout.settings_bar,
            app.settings_scroll,
            Target::SettingsScrollbar,
        );
    } else {
        let (title, detail) = app.empty_message();
        brush.body(layout.note, title, theme::text());
        brush.muted(layout.note_detail, detail);
    }
    layout
        .split
        .paint(brush.canvas, app.rail_split.look(), &SplitStyle::standard());
    // `status` paints its own background and top divider inside `layout.status`, so partial-damage
    // repaints can safely skip it when undamaged.
    if brush.reaches(layout.status) {
        status(app, layout.status).paint(brush.canvas, &app.text);
    }
}

struct Brush<'a, 'b> {
    canvas: &'a mut Canvas<'b>,
    app: &'a App,
    layout: &'a Layout,
}

impl Brush<'_, '_> {
    fn reaches(&self, area: Rect) -> bool {
        !self
            .canvas
            .device(area)
            .intersect(self.canvas.reach())
            .is_empty()
    }

    fn body(&mut self, area: Rect, content: &str, colour: u32) {
        self.app.text.draw_in(
            self.canvas,
            area,
            Align::Left,
            content,
            theme::text_size(),
            colour,
        );
    }

    fn small(&mut self, area: Rect, align: Align, content: &str, colour: u32) {
        self.app.text.draw_in(
            self.canvas,
            area,
            align,
            content,
            theme::small_size(),
            colour,
        );
    }

    fn muted(&mut self, area: Rect, content: &str) {
        self.small(area, Align::Left, content, theme::text_muted());
    }

    fn button(&mut self, area: Rect, label: &str, target: Target) {
        controls::button(
            self.canvas,
            &self.app.text,
            area,
            label,
            &crate::theme::button(Look::Plain, theme::text_size()),
            self.app.state_of(self.layout, target),
        );
    }

    fn step(&mut self, area: Rect, mark: &str, notches: i32) {
        controls::button(
            self.canvas,
            &self.app.text,
            area,
            mark,
            &crate::theme::button(Look::Plain, theme::title_size()),
            self.app.state_of(self.layout, Target::Step(notches)),
        );
    }

    fn scrollbar(&mut self, bar: Scrollbar, scroll: ScrollView, target: Target) {
        let pointed_at = self
            .app
            .pointer
            .is_some_and(|(x, y)| self.layout.target(x, y) == Some(target));
        bar.paint(
            self.canvas,
            scroll.look(ScrollbarLook::standard(), pointed_at),
        );
    }

    fn card(&mut self, area: Rect) {
        card_plate(
            self.canvas,
            area,
            theme::card(),
            theme::card_edge(),
            skin::State::REST,
        );
    }

    fn clipped(&mut self, area: Rect, draw: impl FnOnce(&mut Brush<'_, '_>)) {
        let (app, layout) = (self.app, self.layout);
        self.canvas.clipped(area, |canvas| {
            draw(&mut Brush {
                canvas,
                app,
                layout,
            })
        });
    }
}

enum Surface {
    Card(skin::State),
    Field,
    Button(bool),
}

fn paint_plate(canvas: &mut Canvas, area: Rect, face: u32, edge: u32, radius: i32, kind: Surface) {
    let plate = looks::widget()
        .rest(looks::colour(face))
        .edge(1, looks::colour(edge))
        .corners(looks::rounded(radius));
    looks::paint(canvas, 1.0, |canvas, theme| {
        let area = looks::area(area);
        match kind {
            Surface::Card(state) => skin::card(canvas, theme, area, &plate, state),
            Surface::Field => skin::field(canvas, theme, area, &plate, skin::State::REST),
            Surface::Button(lit) => {
                skin::button(canvas, theme, area, &plate, skin::State::REST.pressed(lit))
            }
        }
    });
}

fn card_plate(canvas: &mut Canvas, area: Rect, face: u32, edge: u32, state: skin::State) {
    paint_plate(
        canvas,
        area,
        face,
        edge,
        theme::radius(),
        Surface::Card(state),
    );
}

#[must_use]
pub fn header_subject(app: &App) -> (String, String) {
    app.device().map_or_else(
        || (t("No device is selected").to_owned(), String::new()),
        |device| {
            (
                crate::localization::message_with_detail(
                    "device-changing",
                    &[("device", &device.name)],
                    "The device being changed",
                    &device.name,
                ),
                device
                    .problem
                    .clone()
                    .unwrap_or_else(|| device.association.clone()),
            )
        },
    )
}

fn header(b: &mut Brush<'_, '_>) {
    let (subject, association) = header_subject(b.app);
    b.app.text.heading().draw_in(
        b.canvas,
        b.layout.title,
        Align::Left,
        &subject,
        theme::title_size(),
        theme::text(),
    );
    let subtitle_colour = if b.app.device().is_some_and(|d| d.problem.is_some()) {
        theme::text_error()
    } else {
        theme::text_muted()
    };
    b.small(
        b.layout.subtitle_area(),
        Align::Left,
        &association,
        subtitle_colour,
    );
    let refresh_label = if b.app.refreshing() {
        t("Refreshing…")
    } else {
        t("Refresh")
    };
    b.button(b.layout.refresh, refresh_label, Target::Refresh);
    let action = b.layout.header_action;
    b.button(b.layout.reset, header_action_label(b.app, action), action);
}

#[must_use]
pub fn header_action_label(app: &App, action: Target) -> &'static str {
    match action {
        Target::ForgetHistory if app.forgetting_history() => t("Forgetting device history…"),
        Target::ForgetHistory => t("Forget device history"),
        _ if app.resetting() => t("Resetting device…"),
        _ => t("Reset this device"),
    }
}

fn rail(b: &mut Brush<'_, '_>) {
    b.muted(b.layout.rail.heading, &device_heading(b.app));
    b.button(b.layout.rail.filter, b.app.filter_label(), Target::Filter);
    if b.layout.rail.rows.is_empty() {
        b.body(b.layout.rail.note, b.app.rail_note(), theme::text_muted());
        return;
    }
    b.clipped(b.layout.rail.rows_area, |b| {
        for row in &b.layout.rail.rows {
            let Some(device) = b.app.inventory.devices.get(row.at) else {
                continue;
            };
            let _control = seeddesk_app_drawing::shown_text::control();
            let selected = b.app.selected == Some(row.device);
            let state = b.app.state_of(b.layout, Target::Device(row.device));
            let face = if selected {
                theme::device_selected()
            } else {
                ButtonPalette::new(
                    theme::device(),
                    theme::device_selected(),
                    theme::button_disabled(),
                )
                .face(state)
            };
            let edge = if selected {
                theme::accent_deep()
            } else {
                theme::device_edge()
            };
            card_plate(
                b.canvas,
                row.area,
                face,
                edge,
                looks::state(state).selected(selected),
            );
            if selected {
                b.canvas.fill_rounded(
                    Rect::new(row.area.x, row.area.y + 6, 3, row.area.height - 12),
                    seeddesk_ui::appearance::theme::with(|t| t.shape.settings.chosen_stripe_radius),
                    theme::accent(),
                );
            }
            let ink = if selected {
                theme::accent()
            } else {
                theme::text_muted()
            };
            match device.kind {
                Kind::Mouse => art::mouse(b.canvas, row.glyph, ink, theme::well()),
                Kind::Touchpad => art::touchpad(b.canvas, row.glyph, ink, theme::well()),
            }
            b.body(row.name, &device.name, theme::text());
            let note_colour = if device.problem.is_some() {
                theme::text_error()
            } else {
                theme::text_muted()
            };
            b.small(
                row.note,
                Align::Left,
                &device_note(b.app, row.at),
                note_colour,
            );
            if !device.configured.is_empty() {
                b.canvas
                    .fill_rounded(row.dot, row.dot.width / 2, theme::override_dot());
            }
        }
    });
    b.scrollbar(b.layout.rail.bar, b.app.rail_scroll, Target::RailScrollbar);
}

pub fn device_heading(app: &App) -> String {
    if app
        .inventory
        .devices
        .iter()
        .any(|device| device.motion_observed.is_none())
    {
        crate::localization::plural(
            "devices-count",
            app.visible_devices().count() as u64,
            &[("count", &app.visible_devices().count().to_string())],
        )
    } else if app.show_all_devices {
        crate::localization::plural(
            "all-devices-count",
            app.inventory.devices.len() as u64,
            &[("count", &app.inventory.devices.len().to_string())],
        )
    } else {
        crate::localization::message(
            "used-devices",
            &[
                ("used", &app.visible_devices().count().to_string()),
                ("total", &app.inventory.devices.len().to_string()),
            ],
        )
    }
}

pub fn device_note(app: &App, at: usize) -> String {
    let Some(device) = app.inventory.devices.get(at) else {
        return String::new();
    };
    if device.problem.is_some() {
        return t("Cannot be changed").to_owned();
    }
    if device.motion_observed == Some(false) {
        return t("No pointer movement seen").to_owned();
    }
    if device.configured.is_empty() {
        t("As SeedDesk gives it").to_owned()
    } else {
        t("Changed here").to_owned()
    }
}

fn speed(b: &mut Brush<'_, '_>) {
    let s = b.layout.speed;
    b.card(s.area);
    let offered = b.app.offers_speed();
    b.body(
        s.reading,
        &speed_reading(b.app),
        if offered {
            theme::text()
        } else {
            theme::text_muted()
        },
    );
    if b.app.device().is_some_and(|d| d.configured.speed.is_some()) {
        b.canvas.fill_rounded(
            s.dot,
            seeddesk_ui::appearance::theme::with(|t| t.shape.settings.page_mouse_override_radius),
            theme::override_dot(),
        );
    }
    b.step(s.slower, "\u{2212}", -1);
    b.step(s.faster, "+", 1);

    // The speed SeedDesk itself gives this device is marked on the rail, so
    // the way back is visible without pressing anything.
    let look = if offered {
        slider::Look::new(b.app.state_of(b.layout, Target::Track)).marked(f64::from(s.standard))
    } else {
        slider::Look::new(ButtonState::Disabled)
    };
    s.slider.paint(b.canvas, look, &SliderStyle::standard());
    b.muted(s.slowest_label, t("Slowest"));
    b.small(
        s.fastest_label,
        Align::Right,
        t("Fastest"),
        theme::text_muted(),
    );
}

pub fn speed_reading(app: &App) -> String {
    app.speed_notch()
        .filter(|_| app.offers_speed())
        .map_or_else(
            || t("Pointer speed: not offered by this device").to_owned(),
            |notch| {
                crate::localization::message(
                    if app.saving_speed() {
                        "pointer-speed-saving"
                    } else {
                        "pointer-speed-value"
                    },
                    &[(
                        "percent",
                        &(notch.clamp(0, model::NOTCHES) * 100 / model::NOTCHES).to_string(),
                    )],
                )
            },
        )
}

fn acceleration(b: &mut Brush<'_, '_>) {
    switch(b, Switch::Acceleration, &b.layout.acceleration.card);
    let figure = &b.layout.acceleration;
    if figure.graph.is_empty() {
        return;
    }
    figure.chart.paint(b.canvas, &b.app.text, None);
    for curve in &figure.series() {
        figure.chart.paint_series(b.canvas, curve);
    }
    b.muted(figure.pointer_label, t("↑ pointer"));
    b.small(
        figure.hand_label,
        Align::Right,
        t("hand →"),
        theme::text_muted(),
    );
}

#[allow(clippy::too_many_arguments)]
fn choice_card(
    b: &mut Brush<'_, '_>,
    card: &ChoiceCard,
    title: &str,
    explanation: &str,
    answers: [&str; 2],
    chosen: Option<usize>,
    overridden: bool,
    enabled: bool,
    target: impl Fn(usize) -> Target,
) {
    b.card(card.area);
    b.body(card.title, title, theme::text());
    b.muted(card.explanation, explanation);
    if overridden {
        b.canvas
            .fill_rounded(card.dot, card.dot.width / 2, theme::override_dot());
    }
    choice::segmented_in(
        b.canvas,
        &b.app.text,
        card.row(),
        &card.answers,
        &answers,
        chosen,
        |answer| {
            if enabled {
                b.app.state_of(b.layout, target(answer))
            } else {
                ButtonState::Disabled
            }
        },
        &theme::segmented(),
    );
}

fn switch(b: &mut Brush<'_, '_>, which: Switch, card: &ChoiceCard) {
    let offered = b.app.offers(which);
    let explanation = if b.app.saving_switch(which) {
        t("Saving… You can choose another answer.")
    } else if offered {
        which.explanation()
    } else {
        t("This device does not offer it.")
    };
    choice_card(
        b,
        card,
        which.title(),
        explanation,
        which.answers(),
        b.app.answer(which),
        b.app.chosen(which),
        offered && b.app.changeable(),
        |answer| Target::Answer(which, answer),
    );
}

/// Always names the keyboard shortcut to re-enable the touchpad in both states, since a user who
/// just turned off their only touchpad needs to read it without a pointer.
#[must_use]
pub fn touchpad_explanation(app: &App) -> &'static str {
    if app.saving_enabled() {
        t("Saving… You can choose another answer.")
    } else if app.offers_enabled() {
        if app.enabled() == Some(false) {
            t("Its touches are ignored. F7 turns it back on.")
        } else {
            t("Off ignores its touches. F7 turns it back on.")
        }
    } else if app.device().is_some_and(|device| {
        device.kind == Kind::Touchpad
            && device.defaults.enabled.is_some()
            && device.problem.is_some()
    }) {
        t("This device cannot be changed right now.")
    } else {
        t("This device does not offer it.")
    }
}

/// Whether the touchpad is overridden (counting an in-flight save, but excluding a choice being
/// withdrawn by an in-flight reset).
#[must_use]
fn touchpad_chosen(app: &App) -> bool {
    app.saving_enabled()
        || (!app.resetting()
            && app
                .device()
                .is_some_and(|device| device.configured.enabled.is_some()))
}

fn touchpad(b: &mut Brush<'_, '_>) {
    // Both halves stay pressable while the touchpad is off — On above all —
    // and pressing the lit one again asks again.
    choice_card(
        b,
        &b.layout.touchpad,
        Touchpad::title(),
        touchpad_explanation(b.app),
        Touchpad::answers(),
        b.app.enabled().map(Touchpad::answer_of),
        touchpad_chosen(b.app),
        b.app.offers_enabled(),
        |answer| Target::Enabled(Touchpad::enabled_by(answer)),
    );
}

/// The wheel's standing amount, which an answer marks only when it is one of those offered.
#[must_use]
pub fn wheel_amount_reading(app: &App) -> String {
    #[allow(clippy::cast_possible_truncation)]
    let percent = (app.wheel_scroll_factor().unwrap_or(1.0) * 100.0).round() as i64;
    crate::localization::message("wheel-amount-reading", &[("percent", &percent.to_string())])
}

#[must_use]
pub fn wheel_explanation(app: &App) -> &'static str {
    if app.saving_wheel_scroll_factor() {
        t("Saving… You can choose another answer.")
    } else {
        t("How far each turn of the wheel scrolls.")
    }
}

fn wheel(b: &mut Brush<'_, '_>, wheel: &layout::WheelLayout) {
    b.card(wheel.area);
    b.body(wheel.reading, &wheel_amount_reading(b.app), theme::text());
    b.muted(wheel.explanation, wheel_explanation(b.app));
    if b.app.wheel_scroll_factor_chosen() {
        b.canvas
            .fill_rounded(wheel.dot, wheel.dot.width / 2, theme::override_dot());
    }
    let labels = std::array::from_fn::<_, { model::WHEEL_ANSWERS }, _>(model::wheel_answer);
    choice::segmented_in(
        b.canvas,
        &b.app.text,
        wheel.row,
        &wheel.answers,
        &labels.each_ref().map(String::as_str),
        b.app.wheel_answer(),
        |answer| b.app.state_of(b.layout, layout::wheel_target(answer)),
        &theme::segmented(),
    );
}

fn practice(b: &mut Brush<'_, '_>) {
    let p = b.layout.practice;
    let pad = p.pad;
    if p.area.is_empty() || pad.is_empty() {
        return;
    }
    b.card(p.area);
    b.body(p.heading, t("Try it here"), theme::text());
    let wheel_colour = if b.app.practice.wheel.is_some() {
        theme::accent()
    } else {
        theme::text_muted()
    };
    b.small(p.wheel, Align::Left, &wheel_reading(b.app), wheel_colour);
    b.small(
        p.peak,
        Align::Right,
        &peak_reading(b.app),
        theme::text_muted(),
    );
    paint_plate(
        b.canvas,
        pad,
        theme::well(),
        theme::well_edge(),
        seeddesk_app_widgets::theme::role_radius(),
        Surface::Field,
    );
    b.clipped(pad.inset(1), |b| {
        for column in 1..6 {
            let x = pad.x + pad.width * column / 6;
            b.canvas
                .fill(Rect::new(x, pad.y + 1, 1, pad.height - 2), theme::grid());
        }
        for row in 1..3 {
            let y = pad.y + pad.height * row / 3;
            b.canvas
                .fill(Rect::new(pad.x + 1, y, pad.width - 2, 1), theme::grid());
        }
        let trail = b.app.practice.trail.iter().copied().collect::<Vec<_>>();
        for pair in trail.windows(2) {
            let fade = 1.0 - b.app.practice.age(pair[0]);
            art::line(
                b.canvas,
                (pair[0].x, pair[0].y),
                (pair[1].x, pair[1].y),
                2.5,
                theme::trail(),
                fade * fade,
            );
        }
        if let Some(last) = trail.last() {
            if b.app.practice.inside {
                art::disc(b.canvas, (last.x, last.y), 4.0, theme::trail(), 1.0);
            }
        } else {
            let _control = seeddesk_app_drawing::shown_text::control();
            b.small(
                pad,
                Align::Centre,
                t("Move the pointer in here, press its buttons, turn its wheel."),
                theme::text_muted(),
            );
        }
    });

    for (index, lamp) in p.lamps.iter().enumerate() {
        if lamp.is_empty() {
            continue;
        }
        let lit = b.app.practice.buttons[index];
        paint_plate(
            b.canvas,
            *lamp,
            if lit {
                theme::accent()
            } else {
                theme::button_disabled()
            },
            if lit {
                theme::accent_deep()
            } else {
                theme::button_edge()
            },
            theme::radius(),
            Surface::Button(lit),
        );
        b.small(
            lamp.inset_xy(4, 0),
            Align::Centre,
            t(BUTTON_NAMES[index]),
            if lit {
                theme::text_on_accent()
            } else {
                theme::text_muted()
            },
        );
    }
}

pub fn peak_reading(app: &App) -> String {
    if app.practice.peak <= 0.0 {
        return t("Quickest so far: nothing yet").to_owned();
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pixels = app.practice.peak.round().min(1.0e9) as u64;
    crate::localization::plural("pointer-peak", pixels, &[("count", &pixels.to_string())])
}

pub fn wheel_reading(app: &App) -> String {
    app.practice.wheel.map_or_else(
        || t("Wheel: not turned yet").to_owned(),
        |wheel| {
            crate::localization::message(
                "wheel-reading",
                &[
                    ("direction", if wheel.upwards { "↑" } else { "↓" }),
                    ("count", &wheel.notches.to_string()),
                ],
            )
        },
    )
}

#[must_use]
pub fn status(app: &App, area: Rect) -> StatusLine {
    status_line::lay_out(&app.text, area, Line::new(app.status()), &Style::document())
}

#[cfg(test)]
pub fn painted(app: &App, scale: i32) -> Vec<u32> {
    let rendered = seeddesk_settings_ui::test_support::Frame::render(
        app.width * scale,
        app.height * scale,
        scale,
        |canvas| frame(canvas, app),
    )
    .with_keep(seeddesk_app_media::frame_png::keep);
    rendered
        .bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| u32::from_le_bytes(*pixel))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mouse::fixture;
    use crate::mouse::model::Switch;
    use seeddesk_app_widgets::status_line::Tone;

    #[track_caller]
    fn assert_matches_full_repaint(bytes: &[u8], app: &App, scale: i32, context: &str) {
        assert!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .zip(painted(app, scale))
                .all(|(pixel, expected)| u32::from_le_bytes(*pixel) == expected),
            "{context}"
        );
    }

    #[test]
    fn motion_damage_matches_a_full_repaint_at_both_output_scales() {
        for scale in [1, 2] {
            let mut app = fixture::app(fixture::two_devices());
            app.text.set_scale(scale);
            let layout = layout::compute(&app);
            let pad = layout.practice.pad;
            app.pointer_moved(f64::from(pad.x + 20), f64::from(pad.y + 20), 100);
            let (width, height) = (app.width * scale, app.height * scale);
            let mut bytes = vec![0; (width * height * 4) as usize];
            frame(&mut Canvas::new(&mut bytes, width, height, scale), &app);
            let damage = app.motion_damage(f64::from(pad.x + 80), f64::from(pad.y + 40), 120);
            let area = damage.box_in(layout.window).unwrap();
            assert!(area.width * area.height < app.width * app.height / 2);
            frame(
                &mut Canvas::damaged(&mut bytes, width, height, scale, area),
                &app,
            );
            assert_matches_full_repaint(&bytes, &app, scale, "pad damage diverged");
            app.motion_damage(10.0, 10.0, 140);
            assert_eq!(
                app.motion_damage(11.0, 10.0, 150),
                seeddesk_app_drawing::frames::Damage::Nothing
            );
            // Hover transitions and a speed drag also update the graph, and
            // must leave the same pixels as repainting the whole window.
            for target in [
                layout.refresh,
                layout.rail.filter,
                layout.rail.rows[1].area,
                layout.acceleration.card.answers[1],
                layout.speed.slider.rail,
            ] {
                frame(&mut Canvas::new(&mut bytes, width, height, scale), &app);
                let (x, y) = seeddesk_settings_ui::test_support::rect_centre(target);
                if target == layout.speed.slider.rail {
                    app.pressed = Some(Target::Track);
                }
                let damage = app.motion_damage(x, y, 200);
                if let Some(area) = damage.box_in(layout.window) {
                    frame(
                        &mut Canvas::damaged(&mut bytes, width, height, scale, area),
                        &app,
                    );
                }
                assert_matches_full_repaint(
                    &bytes,
                    &app,
                    scale,
                    &format!("partial repaint diverged at {target:?}"),
                );
            }
        }
    }

    fn count(pixels: &[u32], colour: u32) -> usize {
        pixels.iter().filter(|found| **found == colour).count()
    }

    #[test]
    fn a_whole_window_is_painted_at_every_scale_it_may_be_given() {
        for scale in [1, 2] {
            let app = fixture::app(fixture::two_devices());
            let pixels = painted(&app, scale);
            assert_eq!(
                pixels.len(),
                (app.width * scale * app.height * scale) as usize
            );
            assert!(count(&pixels, theme::background()) < pixels.len() * 3 / 4);
            assert!(count(&pixels, theme::text()) > 0, "nothing was lettered");
            assert!(count(&pixels, theme::accent()) > 0, "nothing was chosen");
        }
    }

    fn switch_card(app: &App, which: Switch) -> ChoiceCard {
        layout::compute(app)
            .switches
            .iter()
            .find(|entry| entry.switch == which)
            .expect("the switch is on the window")
            .card
    }

    #[test]
    fn the_chosen_half_of_a_switch_is_the_one_wearing_the_colour() {
        let mut app = fixture::app(fixture::two_devices());
        let read = |app: &App, answer: usize| {
            let area = switch_card(app, Switch::PrimaryButton).answers[answer];
            // Sample at `+5`px inside the face to clear the edge, the divider between halves, and
            // the centered label text.
            painted(app, 1)[(area.centre_y() * app.width + area.x + 5) as usize]
        };
        let style = theme::segmented();
        let chosen = style.chosen.face(ButtonState::Idle);
        let plain = style.plain.face(ButtonState::Idle);
        assert_eq!(read(&app, 0), chosen);
        assert_eq!(read(&app, 1), plain);
        app.choose(Switch::PrimaryButton, 1);
        assert_eq!(read(&app, 1), chosen, "the colour follows the choice");
        assert_eq!(read(&app, 0), plain);
        let second = switch_card(&app, Switch::PrimaryButton).answers[1];
        assert_eq!(
            painted(&app, 1)[(second.centre_y() * app.width + second.x) as usize],
            style.divider
        );
    }

    #[test]
    fn a_switch_nobody_can_change_wears_the_switched_off_face_on_both_halves() {
        let app = fixture::app(fixture::two_devices());
        assert!(!app.offers(Switch::Tap), "a plain mouse has no tapping");
        let card = switch_card(&app, Switch::Tap);
        let pixels = painted(&app, 1);
        for area in card.answers {
            assert_eq!(
                pixels[(area.centre_y() * app.width + area.x + 5) as usize],
                theme::segmented().chosen.face(ButtonState::Disabled)
            );
        }
    }

    #[test]
    fn a_device_that_has_been_changed_wears_the_mark_that_says_so() {
        let mut app = fixture::app(fixture::two_devices());
        let layout = layout::compute(&app);
        let dot = layout.rail.rows[0].dot;
        let read = |app: &App| {
            painted(app, 1)[(dot.centre_y() * app.width + dot.x + dot.width / 2) as usize]
        };
        assert_ne!(read(&app), theme::override_dot());
        app.choose(Switch::PrimaryButton, 1);
        assert_eq!(read(&app), theme::override_dot());
    }

    #[test]
    fn a_window_with_nothing_plugged_in_says_so_instead_of_showing_settings() {
        let app = fixture::app(crate::mouse::service::Inventory::default());
        let pixels = painted(&app, 1);
        assert!(count(&pixels, theme::accent()) == 0, "nothing is chosen");
        let layout = layout::compute(&app);
        assert!(
            layout.speed.slider.rail.is_empty() || {
                let track = layout.speed.slider.rail;
                pixels[(track.centre_y() * app.width + track.x + track.width / 2) as usize]
                    == theme::background()
            }
        );
    }

    #[test]
    fn the_speed_reading_says_where_on_its_scale_the_handle_is() {
        let mut app = fixture::app(fixture::two_devices());
        assert_eq!(speed_reading(&app), "Pointer speed: 50%");
        app.step_speed(2);
        assert_eq!(speed_reading(&app), "Pointer speed: 60%");
        app.select(2);
        app.commit_speed(0);
        assert_eq!(
            speed_reading(&app),
            format!("Pointer speed: {}%", model::SLOWEST_PERCENT),
            "the slowest the scale offers is the slowest it can be asked for"
        );
    }

    #[test]
    fn the_pad_says_what_the_physical_device_last_did() {
        let mut app = fixture::app(fixture::two_devices());
        assert_eq!(wheel_reading(&app), "Wheel: not turned yet");
        assert_eq!(peak_reading(&app), "Quickest so far: nothing yet");
        let pad = layout::compute(&app).practice.pad;
        let inside = (f64::from(pad.x + 10), f64::from(pad.centre_y()));
        app.pointer_moved(inside.0, inside.1, 1_000);
        app.pointer_moved(inside.0 + 100.0, inside.1, 1_100);
        assert_eq!(peak_reading(&app), "Quickest so far: 1000 pixels a second");
        app.wheel(-1);
        assert_eq!(wheel_reading(&app), "Wheel \u{2191} 1");
        app.wheel(-1);
        assert_eq!(wheel_reading(&app), "Wheel \u{2191} 2");
        app.wheel(1);
        assert_eq!(wheel_reading(&app), "Wheel \u{2193} 1");
    }

    #[test]
    fn a_trail_is_drawn_only_inside_the_pad() {
        let mut app = fixture::app(fixture::two_devices());
        let pad = layout::compute(&app).practice.pad;
        for step in 0..20 {
            app.pointer_moved(
                f64::from(pad.x + 6 + step * 3),
                f64::from(pad.centre_y()),
                1_000 + step as u32 * 10,
            );
        }
        let pixels = painted(&app, 1);
        let mut inside = 0;
        for (index, colour) in pixels.iter().enumerate() {
            if *colour != theme::trail() {
                continue;
            }
            let (x, y) = ((index as i32) % app.width, (index as i32) / app.width);
            assert!(pad.holds(f64::from(x), f64::from(y)), "trail at {x},{y}");
            inside += 1;
        }
        assert!(inside > 0, "the movement left no trail at all");
    }

    #[test]
    fn a_lamp_lights_for_the_button_that_is_really_held() {
        let mut app = fixture::app(fixture::two_devices());
        let lamp = layout::compute(&app).practice.lamps[2];
        let read = |app: &App| painted(app, 1)[(lamp.centre_y() * app.width + lamp.x + 6) as usize];
        assert_ne!(read(&app), theme::accent());
        app.physical_button(2, true);
        assert_eq!(read(&app), theme::accent());
        app.physical_button(2, false);
        assert_ne!(read(&app), theme::accent());
    }

    #[test]
    fn the_curve_in_force_is_drawn_where_its_values_say_and_the_other_quietly_beside_it() {
        let mut app = fixture::app(fixture::two_devices());
        let figure = layout::compute(&app).acceleration;
        let chart = &figure.chart;
        assert_eq!(
            chart.plot,
            figure.graph.inset(6),
            "the grid and the curves stand in from the well's edge"
        );
        assert_eq!(figure.in_force, Some(0), "the device accelerates nothing");
        let width = app.width;
        let at = |pixels: &[u32], x: i32, y: i32| pixels[(y * width + x) as usize];
        let near = |pixels: &[u32], (along, value): (f64, f64), wanted: &dyn Fn(u32) -> bool| {
            let (x, y) = chart.place(along, value);
            let (x, y) = (x.round() as i32, y.round() as i32);
            (y - 2..=y + 2).any(|row| wanted(at(pixels, x, row)))
        };
        let accent = |colour: u32| colour == theme::accent();
        let quiet =
            |colour: u32| ![theme::well(), theme::grid(), theme::accent()].contains(&colour);
        // Points clear of the grid's lines at the quarters, where the two
        // curves stand well apart.
        let samples = [5, 11, 19];

        let pixels = painted(&app, 1);
        for index in samples {
            let [flat, adaptive] = [figure.curves[0][index], figure.curves[1][index]];
            assert!(
                near(&pixels, flat, &accent),
                "the flat curve, in force, at {flat:?}"
            );
            assert!(!near(&pixels, adaptive, &accent), "{adaptive:?}");
            assert!(
                near(&pixels, adaptive, &quiet),
                "the other curve, at {adaptive:?}"
            );
        }
        // The grid: a line across at each quarter, and none along the plot's
        // own edges.
        let plot = chart.plot;
        assert_eq!(chart.x_ticks.len(), 3);
        assert_eq!(chart.y_ticks.len(), 3);
        for tick in &chart.y_ticks {
            let y = tick.at.round() as i32;
            assert_eq!(at(&pixels, plot.x + 2, y), theme::grid(), "{}", tick.value);
        }
        for tick in &chart.x_ticks {
            let x = tick.at.round() as i32;
            assert_eq!(at(&pixels, x, plot.y + 2), theme::grid(), "{}", tick.value);
        }
        assert_eq!(at(&pixels, plot.x + 2, plot.y), theme::well());
        assert_eq!(at(&pixels, plot.right() - 1, plot.y + 2), theme::well());

        app.choose(Switch::Acceleration, 1);
        let figure = layout::compute(&app).acceleration;
        assert_eq!(figure.in_force, Some(1));
        let pixels = painted(&app, 1);
        for index in samples {
            let [flat, adaptive] = [figure.curves[0][index], figure.curves[1][index]];
            assert!(
                near(&pixels, adaptive, &accent),
                "the adaptive curve, in force, at {adaptive:?}"
            );
            assert!(!near(&pixels, flat, &accent), "{flat:?}");
            assert!(near(&pixels, flat, &quiet), "the flat one, at {flat:?}");
        }

        let before = figure.curves[1][19];
        app.step_speed(4);
        let figure = layout::compute(&app).acceleration;
        let after = figure.curves[1][19];
        assert!(after.1 > before.1, "{before:?} became {after:?}");
        let pixels = painted(&app, 1);
        assert!(near(&pixels, after, &accent));
        assert!(!near(&pixels, before, &accent));
    }

    #[test]
    fn a_refusal_is_lettered_in_the_colour_a_refusal_is_lettered_in() {
        let mut app = fixture::app(fixture::two_devices());
        let trouble = Style::document().inks.of(Tone::Trouble);
        let plain = count(&painted(&app, 1), trouble);
        app.choose(Switch::Tap, 1);
        assert!(count(&painted(&app, 1), trouble) > plain);
    }

    #[test]
    fn the_line_along_the_bottom_stands_on_the_document_ground_under_one_divider() {
        let app = fixture::app(fixture::two_devices());
        let layout = layout::compute(&app);
        let style = Style::document();
        assert_eq!(layout.status.height, style.height);
        assert_eq!(layout.status.bottom(), layout.window.bottom());
        let pixels = painted(&app, 1);
        let at = |x: i32, y: i32| pixels[(y * app.width + x) as usize];
        let edge = app.width - 1;
        assert_eq!(
            Some(at(edge, app.height - 1)),
            style.ground,
            "the line along the bottom reaches the corner"
        );
        assert_eq!(Some(at(edge, layout.status.y)), style.divider);
        assert_eq!(
            at(edge, layout.status.y - 1),
            theme::background(),
            "the bar's own divider is the only line over it"
        );
    }

    #[test]
    fn a_new_line_is_repainted_by_damage_to_the_bar_alone() {
        for scale in [1, 2] {
            let mut app = fixture::app(fixture::two_devices());
            app.text.set_scale(scale);
            let layout = layout::compute(&app);
            let (width, height) = (app.width * scale, app.height * scale);
            let mut bytes = vec![0; (width * height * 4) as usize];
            frame(&mut Canvas::new(&mut bytes, width, height, scale), &app);
            app.choose(Switch::Tap, 1);
            assert!(app.status().is_trouble());
            frame(
                &mut Canvas::damaged(&mut bytes, width, height, scale, layout.status),
                &app,
            );
            assert_matches_full_repaint(
                &bytes,
                &app,
                scale,
                &format!("the bar drew something outside itself at scale {scale}"),
            );
        }
    }
}
