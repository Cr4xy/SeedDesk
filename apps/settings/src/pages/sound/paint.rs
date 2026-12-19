//! Pure drawing pass over boxes computed once by `crate::pages::sound::layout`, ensuring painted
//! output, hit-testing, and Point-at inspection match by construction.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::text::{Align, Text};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_ui::ButtonState;
use seeddesk_app_widgets::chip::{self, Chip};
use seeddesk_app_widgets::colour_picker::swatch::{self, SwatchStyle};
use seeddesk_app_widgets::controls;
use seeddesk_app_widgets::slider::{self, SliderStyle};
use seeddesk_ui::appearance::skin;

use crate::pages::sound::layout::{self, Entry, Layout, Piece, Placed, Subject, Tab, Target};
use crate::pages::sound::theme;

pub const WINDOW_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

#[derive(Clone, Copy, Debug, Default)]
pub struct Feedback<'a> {
    pub hovered: Option<&'a Target>,
    pub pressed: Option<&'a Target>,
    pub focus: Option<Subject>,
}

impl Feedback<'_> {
    fn state(&self, target: &Target, enabled: bool) -> ButtonState {
        ButtonState::from_pointer(
            enabled,
            self.hovered == Some(target),
            self.pressed == Some(target),
        )
    }
}

pub fn window(canvas: &mut Canvas, text: &Text, layout: &Layout, feedback: Feedback<'_>) {
    canvas.clear(theme::role_background());
    canvas.fill(layout.toolbar, theme::role_chrome());
    canvas.fill(
        Rect::new(
            layout.toolbar.x,
            layout.toolbar.bottom() - 1,
            layout.toolbar.width,
            1,
        ),
        theme::role_divider(),
    );
    let mut tabs = layout::tab_strip(layout.tab);
    for (tab, shown) in tabs.iter_mut().zip(Tab::ALL) {
        *tab = tab.state(feedback.state(&Target::Show(shown), true));
    }
    seeddesk_app_widgets::tabs::paint(
        canvas,
        text,
        &layout.tabs,
        &tabs,
        &layout::tab_style(),
        ButtonState::Idle,
    );
    // The notice's ground first: its Retry stands on it, among the chrome.
    if let Some(notice) = &layout.notice {
        notice.paint(canvas, text);
    }
    for placed in &layout.chrome {
        piece(canvas, text, placed, feedback);
    }

    let list = layout.list;
    canvas.clipped(list, |canvas| {
        for entry in &layout.entries {
            if entry.area.bottom() < list.y || entry.area.y > list.bottom() {
                continue;
            }
            panel(canvas, text, entry, feedback);
        }
        if let Some(said) = &layout.empty {
            let middle = Rect::new(
                list.x + theme::role_padding(),
                list.y + 40,
                list.width - theme::role_padding() * 2,
                24,
            );
            text.draw_in(
                canvas,
                middle,
                Align::Centre,
                said,
                theme::text_size(),
                theme::role_text_muted(),
            );
        }
    });

    layout
        .bar
        .paint(canvas, seeddesk_app_widgets::scrollbar::Look::standard());

    layout.status.paint(canvas, text);
}

pub const PANEL_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

fn panel(canvas: &mut Canvas, text: &Text, entry: &Entry, feedback: Feedback<'_>) {
    let face = if entry.is_default {
        theme::card_default()
    } else {
        theme::role_card()
    };
    let focused = feedback.focus == Some(entry.subject);
    let edge = if focused {
        theme::card_focused_edge()
    } else {
        theme::role_card_edge()
    };
    let card = looks::widget()
        .rest(looks::colour(face))
        .edge(1, looks::colour(edge))
        .corners(looks::rounded(theme::role_card_radius()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(entry.area),
            &card,
            skin::State::REST
                .selected(entry.is_default)
                .focused(focused),
        );
    });
    for placed in &entry.pieces {
        piece(canvas, text, placed, feedback);
    }
}

pub const PIECE_DRAW: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Draw);

fn piece(canvas: &mut Canvas, text: &Text, placed: &Placed, feedback: Feedback<'_>) {
    let area = placed.area;
    match &placed.piece {
        Piece::Title(title) => {
            text.draw_in(
                canvas,
                area,
                Align::Left,
                title,
                theme::title_text_size(),
                theme::role_text_strong(),
            );
        }
        Piece::Detail(words) | Piece::Caption(words) => {
            text.draw_in(
                canvas,
                area,
                Align::Left,
                words,
                theme::small_text_size(),
                theme::role_text_muted(),
            );
        }
        Piece::Reading(reading) => {
            text.draw_in(
                canvas,
                area,
                Align::Right,
                reading,
                theme::text_size(),
                theme::role_text(),
            );
        }
        Piece::Badge {
            text: label,
            colour,
        } => chip::chip(
            canvas,
            text,
            area,
            &Chip::new(label),
            ButtonState::Idle,
            ButtonState::Idle,
            &theme::badge(*colour),
        ),
        Piece::Button {
            target,
            label,
            look,
            enabled,
        } if target.is_sound_switch() => seeddesk_app_widgets::switch::switch(
            canvas,
            text,
            area,
            label,
            *look == layout::Look::Engaged,
            feedback.state(target, *enabled),
            &seeddesk_app_widgets::switch::SwitchStyle::standard(),
        ),
        Piece::Button {
            target,
            label,
            look,
            enabled,
        } => controls::button(
            canvas,
            text,
            area,
            label,
            &crate::theme::button(look.shared(), theme::text_size()),
            feedback.state(target, *enabled),
        ),
        Piece::Chip {
            target,
            label,
            chosen,
            enabled,
        } => chip::chip(
            canvas,
            text,
            area,
            &Chip::new(label).selected(*chosen),
            feedback.state(target, *enabled),
            ButtonState::Idle,
            &theme::chip(),
        ),
        Piece::Slider {
            target,
            value,
            maximum,
            mark,
            muted,
            from_mark,
            enabled,
            ..
        } => {
            let mut look = slider::Look::new(feedback.state(target, *enabled));
            if let Some(mark) = mark {
                look = look.marked(f64::from(*mark));
                if *from_mark {
                    look = look.filled_from(f64::from(*mark));
                }
            }
            let style = SliderStyle::standard();
            let style = if *muted {
                style.filled_with(theme::role_fill_muted())
            } else if mark.is_some_and(|mark| !*from_mark && *value > mark) {
                style.filled_with(theme::role_fill_loud())
            } else {
                style
            };
            layout::slider(area, *value, *maximum).paint(canvas, look, &style);
        }
        Piece::Swatch {
            target,
            colour,
            chosen,
            ..
        } => swatch::swatch(
            canvas,
            area,
            *colour,
            swatch::Look::new(*chosen, feedback.state(target, true)),
            &SwatchStyle::standard(),
        ),
        Piece::Meter {
            peak, rms, live, ..
        } => {
            // The loudest moments behind, the average in front: a bar that
            // flickers to its peaks alone would be hard to read at a glance.
            let peak = if *live { *peak } else { 0 };
            let rms = if *live { *rms } else { 0 };
            seeddesk_app_widgets::progress::progress_bar(
                canvas,
                area,
                f64::from(peak) / 1000.0,
                &theme::meter_peak(),
            );
            seeddesk_app_widgets::progress::progress_bar(
                canvas,
                area,
                f64::from(rms) / 1000.0,
                &theme::meter_average(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Feedback;
    use crate::pages::sound::app::{App, Press};
    use crate::pages::sound::fixture::{
        desk_microphone, machine, machine_with_microphone, MICROPHONE_CONNECTION, MICROPHONE_NUMBER,
    };
    use crate::pages::sound::hardware::Report;
    use crate::pages::sound::host::Update;
    use crate::pages::sound::layout::Look;
    use crate::pages::sound::layout::{Subject, Target};
    use crate::pages::sound::theme;
    use crate::test_support::keep_rendered;
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_app_drawing::text::Text;
    use seeddesk_app_services::device_controls::{Rgb, Value};
    use seeddesk_app_ui::{hover_tint_argb, ButtonState};
    use seeddesk_app_widgets::colour_picker::swatch::SwatchStyle;
    use seeddesk_app_widgets::slider::SliderStyle;
    use seeddesk_app_widgets::status_line::{Inks, Style, Tone};
    use seeddesk_settings_ui::test_support::{rect_centre, Frame as CanvasFrame};
    use seeddesk_sound::DeviceKind;

    struct Frame {
        app: App,
        canvas: CanvasFrame,
        width: i32,
        height: i32,
        scale: i32,
    }

    impl Frame {
        fn new(width: i32, height: i32, scale: i32) -> Self {
            let mut app = App::new(Text::new().expect("the compiled-in font"));
            app.resize(width, height);
            app.describes(Update::Described(Box::new(machine())));
            Self {
                app,
                canvas: CanvasFrame {
                    bytes: vec![0; (width * scale * height * scale * 4) as usize],
                    width: width * scale,
                    height: height * scale,
                    scale,
                },
                width,
                height,
                scale,
            }
        }

        fn draw(&mut self) {
            self.canvas = keep_rendered(
                self.width * self.scale,
                self.height * self.scale,
                self.scale,
                |canvas| {
                    self.app.draw(canvas);
                },
            );
        }

        fn pixel(&self, x: i32, y: i32) -> u32 {
            self.canvas.pixel(x * self.scale, y * self.scale)
        }
    }

    #[test]
    fn a_window_is_drawn_into_every_pixel_of_its_buffer() {
        let mut frame = Frame::new(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, 1);
        frame.draw();
        frame.canvas.assert_opaque();
        assert_eq!(
            frame.pixel(2, 2),
            theme::role_chrome(),
            "the bar across the top"
        );
        assert_eq!(
            Some(frame.pixel(2, theme::INITIAL_HEIGHT - 2)),
            Style::document().ground,
            "and the line along the bottom"
        );
    }

    #[test]
    fn the_input_meter_paints_peak_and_average_then_clears_real_silence() {
        use crate::pages::sound::layout::Piece;
        use seeddesk_sound::diagnostics::{Signal, Update as TestUpdate};
        let mut frame = Frame::new(theme::INITIAL_WIDTH, 1200, 1);
        frame.app.key(Press::Letter('4'), false);
        frame.app.start_microphone_test(0);
        let token = frame
            .app
            .test_state()
            .expect("the selected input has a test")
            .token;
        frame.app.sound_test_update(
            token,
            TestUpdate::Signal(Signal {
                peak: 1.0,
                rms: 0.031_622_775,
                frames: 4800,
            }),
        );
        let meter = frame
            .app
            .layout()
            .entries
            .iter()
            .flat_map(|entry| &entry.pieces)
            .find(|placed| matches!(placed.piece, Piece::Meter { .. }))
            .expect("the active input has a measured meter")
            .area;
        let average = (meter.x + meter.width / 4, meter.centre_y());
        let peak = (meter.x + 3 * meter.width / 4, meter.centre_y());
        frame.draw();
        assert_eq!(
            frame.pixel(average.0, average.1),
            theme::meter_average().fill
        );
        assert_eq!(frame.pixel(peak.0, peak.1), theme::meter_peak().fill);
        frame
            .app
            .sound_test_update(token, TestUpdate::Signal(Signal::default()));
        frame.draw();
        assert_eq!(
            Some(frame.pixel(average.0, average.1)),
            theme::meter_peak().track
        );
        assert_eq!(Some(frame.pixel(peak.0, peak.1)), theme::meter_peak().track);
        frame.app.stop_sound_test();
        assert!(frame
            .app
            .layout()
            .entries
            .iter()
            .flat_map(|entry| &entry.pieces)
            .all(|placed| !matches!(placed.piece, Piece::Meter { .. })));
    }

    #[test]
    fn a_refusal_is_written_in_the_colour_of_trouble_above_the_line_along_the_bottom() {
        let mut frame = Frame::new(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, 1);
        frame.app.describes(Update::Refused(
            "Could not set that volume: the sound server did not allow this.".into(),
        ));
        let notice = frame.app.layout().notice.clone().expect("a notice");
        let status = frame.app.layout().status.clone();
        frame.draw();
        assert_eq!(
            frame.pixel(notice.area.x + 2, notice.area.y),
            theme::role_chrome(),
            "the refusal stands on the bar's ground, with no rule over it"
        );
        assert!(frame
            .canvas
            .holds(notice.message, Inks::standard().of(Tone::Trouble)));
        assert_eq!(
            Some(frame.pixel(status.area.x + 2, status.area.centre_y())),
            Style::document().ground
        );
        assert!(frame
            .canvas
            .holds(status.message, Inks::standard().of(Tone::Quiet)));

        frame
            .app
            .describes(Update::Gone("There is no sound server answering.".into()));
        let status = frame.app.layout().status.clone();
        frame.draw();
        assert!(
            frame
                .canvas
                .holds(status.message, Inks::standard().of(Tone::Trouble)),
            "a server that is not there is said as trouble along the bottom too"
        );
    }

    #[test]
    fn the_device_the_machine_is_playing_through_is_drawn_apart_from_the_others() {
        let mut frame = Frame::new(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, 1);
        frame.draw();
        let panels = frame
            .app
            .layout()
            .entries
            .iter()
            .map(|entry| entry.area)
            .collect::<Vec<_>>();
        let inside = |area: Rect| (area.x + area.width / 2, area.bottom() - 3);
        let (x, y) = inside(panels[0]);
        assert_eq!(frame.pixel(x, y), theme::card_default());
        let (x, y) = inside(panels[1]);
        assert_eq!(frame.pixel(x, y), theme::role_card());
    }

    #[test]
    fn a_hovered_button_wears_the_standard_tint_of_its_resting_face() {
        let mut frame = Frame::new(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, 1);
        let target = Target::Mute(Subject::Device(DeviceKind::Output, 0));
        let area = frame.app.layout().area_of(&target).expect("a button");
        // Inside the button's own edge and to the left of its centred label,
        // so what is sampled is the face rather than a letter on it.
        let (x, y) = (area.x + 4, area.centre_y());
        let over = rect_centre(area);

        let palette = crate::theme::button(Look::Ordinary.shared(), theme::text_size()).palette;
        frame.draw();
        assert_eq!(frame.pixel(x, y), palette.face(ButtonState::Idle));

        frame.app.pointer_moved(over.0, over.1);
        frame.draw();
        assert_eq!(
            frame.pixel(x, y),
            hover_tint_argb(palette.face(ButtonState::Idle))
        );

        frame.app.pressed(over.0, over.1);
        frame.draw();
        assert_eq!(frame.pixel(x, y), palette.face(ButtonState::Pressed));
    }

    #[test]
    fn a_muted_device_is_drawn_muted_and_a_loud_one_is_drawn_loud() {
        let filled = |percent: i32, muted: bool| {
            let mut world = machine();
            world.outputs[0].muted = muted;
            world.outputs[0].volume = crate::pages::sound::layout::volume_at_percent(
                &[
                    seeddesk_sound::wire::NORMAL_VOLUME,
                    seeddesk_sound::wire::NORMAL_VOLUME,
                ],
                percent,
            );
            let mut frame = Frame::new(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, 1);
            frame.app.describes(Update::Described(Box::new(world)));
            let track = frame
                .app
                .layout()
                .area_of(&Target::Volume(Subject::Device(DeviceKind::Output, 0)))
                .expect("a track");
            frame.draw();
            frame.pixel(track.x + 2, track.centre_y())
        };
        assert_eq!(filled(80, false), SliderStyle::standard().fill);
        assert_eq!(filled(80, true), theme::role_fill_muted());
        assert_eq!(
            filled(130, false),
            theme::role_fill_loud(),
            "past what the server calls normal, the fill says so"
        );
    }

    #[test]
    fn a_window_on_a_high_resolution_screen_is_drawn_at_that_resolution() {
        let mut frame = Frame::new(600, 400, 2);
        frame.app.text.set_scale(2);
        frame.draw();
        assert_eq!(frame.canvas.bytes.len(), (600 * 2 * 400 * 2 * 4) as usize);
        frame.canvas.assert_opaque();
    }

    #[test]
    fn a_window_with_nothing_in_it_still_draws_its_bar_and_its_line() {
        let (width, height) = (theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        let mut app = App::new(Text::new().expect("the compiled-in font"));
        app.resize(width, height);
        CanvasFrame::render(width, height, 1, |canvas| app.draw(canvas)).assert_opaque();
    }

    #[test]
    fn every_look_a_button_can_wear_has_faces_of_its_own() {
        let palette = |look: Look| crate::theme::button(look.shared(), theme::text_size()).palette;
        let faces = [Look::Ordinary, Look::Engaged, Look::Danger]
            .map(|look| palette(look).face(ButtonState::Idle));
        let mut distinct = faces.to_vec();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), 3);
        assert_eq!(
            palette(Look::Ordinary).face(ButtonState::Hovered),
            hover_tint_argb(faces[0])
        );
    }

    #[test]
    fn a_balance_is_filled_from_the_middle_and_a_volume_from_its_left_hand_end() {
        let mut world = machine();
        world.outputs[0].volume = vec![seeddesk_sound::wire::NORMAL_VOLUME, 0];
        let mut frame = Frame::new(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, 1);
        frame.app.describes(Update::Described(Box::new(world)));
        let balance = frame
            .app
            .layout()
            .area_of(&Target::Balance(DeviceKind::Output, 0))
            .expect("a balance");
        frame.draw();
        let y = balance.centre_y();
        assert_eq!(
            frame.pixel(balance.x + balance.width / 2 + 12, y),
            SliderStyle::standard().rail,
            "a balance leaning left leaves the right of its track empty"
        );
        assert_eq!(
            frame.pixel(balance.x + balance.width / 2 - 6, y),
            SliderStyle::standard().fill,
            "and fills from the middle back to where it leans"
        );

        let mut frame = Frame::new(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, 1);
        let volume = frame
            .app
            .layout()
            .area_of(&Target::Volume(Subject::Device(DeviceKind::Output, 0)))
            .expect("a volume");
        frame.draw();
        assert_eq!(
            frame.pixel(volume.x + 2, volume.centre_y()),
            SliderStyle::standard().fill
        );
    }

    #[test]
    fn a_swatch_is_drawn_in_its_own_colour_and_the_chosen_one_is_ringed() {
        let mut frame = Frame::new(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, 1);
        frame
            .app
            .describes(Update::Described(Box::new(machine_with_microphone())));
        frame.app.hardware_report(Report {
            devices: vec![desk_microphone()],
            applied: [(MICROPHONE_CONNECTION, 0)].into_iter().collect(),
        });
        frame.app.key(Press::Letter('4'), false);
        let swatch = |colour| {
            Target::HardwareSet(
                MICROPHONE_NUMBER,
                "colour".to_owned(),
                Value::Colour(colour),
            )
        };
        let green = swatch(Rgb::new(0, 200, 80));
        let blue = swatch(Rgb::new(0, 80, 255));
        let green_area = frame.app.layout().area_of(&green).expect("a swatch");
        let blue_area = frame.app.layout().area_of(&blue).expect("a swatch");
        frame.draw();
        assert_eq!(
            frame.pixel(green_area.x + green_area.width / 2, green_area.centre_y()),
            0xff00_c850,
            "the face is the colour"
        );
        assert_eq!(
            frame.pixel(green_area.x + 1, green_area.centre_y()),
            SwatchStyle::standard().chosen_edge,
            "the chosen colour wears a ring"
        );
        assert_eq!(
            frame.pixel(blue_area.x + blue_area.width / 2, blue_area.centre_y()),
            0xff00_50ff
        );
        assert_eq!(
            frame.pixel(blue_area.x, blue_area.centre_y()),
            SwatchStyle::standard().edge,
            "and the others do not"
        );
    }

    #[test]
    fn nothing_is_hovered_or_pressed_by_default() {
        let feedback = Feedback::default();
        assert_eq!(feedback.state(&Target::Reread, true), ButtonState::Idle);
        assert_eq!(
            feedback.state(&Target::Reread, false),
            ButtonState::Disabled
        );
    }
}
