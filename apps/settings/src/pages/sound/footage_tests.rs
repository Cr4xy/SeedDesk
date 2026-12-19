use super::*;
use crate::pages::sound::app::{App, Press};
use crate::pages::sound::fixture::desk_microphone;
use crate::pages::sound::layout::{Piece, Target};
use crate::pages::sound::{hardware, inspect, theme};
use seeddesk_app_drawing::text::Text;

fn recorded_window(machine: &Machine) -> App {
    let mut app = App::new(Text::new().expect("the compiled-in font"));
    app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
    app.describes(Update::Described(Box::new(machine.world())));
    app
}

fn labels(app: &mut App) -> Vec<String> {
    inspect::inventory(app, 512)
        .nodes
        .into_iter()
        .map(|node| node.label)
        .collect()
}

#[track_caller]
fn assert_shows(labels: &[String], expected: &str) {
    assert!(
        labels.iter().any(|label| label.contains(expected)),
        "{expected} is shown: {labels:#?}"
    );
}

#[test]
fn a_recording_shows_an_ordinary_computers_sound_and_no_trouble() {
    let mut app = recorded_window(&Machine::new());
    let outputs = labels(&mut app);
    assert_shows(&outputs, "Built-in Speakers");
    assert_shows(&outputs, "Screen (HDMI)");
    app.key(Press::Letter('4'), false);
    let inputs = labels(&mut app);
    assert_shows(&inputs, "Built-in Microphone");
    for label in outputs.iter().chain(&inputs) {
        assert!(
            !label.to_lowercase().contains("sound server answering"),
            "the page says nothing about a missing sound server: {label}"
        );
    }
}

#[test]
fn the_stand_in_is_the_same_in_every_take() {
    let one = Machine::new();
    let other = Machine::new();
    assert_eq!(one.world(), other.world());
    assert_eq!(
        labels(&mut recorded_window(&one)),
        labels(&mut recorded_window(&other))
    );
}

#[test]
fn a_usb_device_a_driver_offers_stands_beside_the_input_of_its_own_card() {
    let microphone = desk_microphone();
    let mut machine = Machine::new();
    assert!(machine.plug(std::slice::from_ref(&microphone)));
    assert!(
        !machine.plug(std::slice::from_ref(&microphone)),
        "the same device offered again plugs in nothing more"
    );
    let world = machine.world();
    // Placed without asking the recording machine where any card is.
    let placed = hardware::place(std::slice::from_ref(&microphone), &world, &|_| None);
    let Some((DeviceKind::Input, input)) = placed[0].beside else {
        panic!("the device stands beside an input: {placed:#?}");
    };
    let input = world.device(DeviceKind::Input, input).unwrap();
    assert_eq!(input.label(), microphone.device.name);
    assert!(world.cards.iter().all(
        |card| card.property("alsa.card").is_none() && card.property("api.alsa.card").is_none()
    ));

    let mut app = recorded_window(&machine);
    app.hardware_report(hardware::Report {
        devices: vec![microphone],
        applied: std::collections::BTreeMap::new(),
    });
    app.key(Press::Letter('4'), false);
    assert_shows(&labels(&mut app), "Desk Microphone");

    assert!(
        machine.plug(&[]),
        "an unplugged device takes its card along"
    );
    assert_eq!(machine.world(), Machine::new().world());
}

#[test]
fn a_change_the_hand_makes_is_kept() {
    let mut machine = Machine::new();
    let quieter = vec![seeddesk_sound::protocol::volume_of(30); 2];
    let order = Order::named_in(
        &machine.world(),
        1,
        Command::DeviceVolume {
            kind: DeviceKind::Output,
            index: 0,
            channels: quieter.clone(),
        },
    )
    .unwrap();
    let heard = machine.carry_out(&order);
    let [Update::Described(world)] = heard.as_slice() else {
        panic!("the change is described at once: {heard:#?}");
    };
    assert_eq!(world.applied, 1);
    assert_eq!(world.device(DeviceKind::Output, 0).unwrap().volume, quieter);
}

fn ordered(machine: &mut Machine, sequence: u64, command: Command) -> World {
    let order = Order::named_in(&machine.world(), sequence, command).unwrap();
    let heard = machine.carry_out(&order);
    let [Update::Described(world)] = heard.as_slice() else {
        panic!("the change is carried out and described at once: {heard:#?}");
    };
    assert_eq!(world.applied, sequence);
    *world.clone()
}

#[test]
fn mono_listening_makes_a_mono_output_of_the_speakers_and_stereo_takes_it_away() {
    let mut machine = Machine::new();
    let mono = ordered(
        &mut machine,
        1,
        Command::Mono {
            output: 0,
            enabled: true,
        },
    );
    let made = listening::mono_output(&mono.outputs, SPEAKERS).expect("a mono output");
    assert_eq!(made.label(), "Mono listening");
    assert_eq!(made.channel_map, [0]);
    assert_eq!(made.card, INVALID_INDEX);
    assert_eq!(
        mono.server.as_ref().unwrap().default_sink.as_deref(),
        Some(made.name.as_str()),
        "the speakers were the default output, so their mono output is"
    );
    assert!(
        mono.inputs
            .iter()
            .any(|input| input.monitor == made.index && input.owner_module == made.owner_module),
        "the mono output brings its monitor"
    );
    let made = made.index;

    let mut app = recorded_window(&machine);
    let shown = labels(&mut app);
    assert_shows(&shown, "Mono listening");

    // Mono listening of a mono output is refused, as a real server's is.
    let order = Order::named_in(
        &machine.world(),
        2,
        Command::Mono {
            output: made,
            enabled: true,
        },
    )
    .unwrap();
    let heard = machine.carry_out(&order);
    assert!(
        matches!(heard.as_slice(), [Update::Refused(_), Update::Described(world)] if world.applied == 2),
        "{heard:#?}"
    );

    // Return to stereo names the mono output itself.
    let stereo = ordered(
        &mut machine,
        3,
        Command::Mono {
            output: made,
            enabled: false,
        },
    );
    let before = Machine::new().world();
    assert_eq!(stereo.outputs, before.outputs);
    assert_eq!(stereo.inputs, before.inputs);
    assert_eq!(stereo.server, before.server);

    // A second time, the module is loaded again under the same number.
    let again = ordered(
        &mut machine,
        4,
        Command::Mono {
            output: 0,
            enabled: true,
        },
    );
    assert_eq!(again.outputs, mono.outputs, "every take the same");
}

fn answer(app: &mut App, machine: &mut Machine) {
    for order in std::mem::take(&mut app.outbox) {
        for update in machine.carry_out(&order) {
            app.describes(update);
        }
    }
}

fn click_and_rest(app: &mut App, target: &Target) {
    let area = app.layout().area_of(target).expect("a placed control");
    let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
    app.pointer_moved(x, y);
    app.pressed(x, y);
    app.released(x, y);
}

fn chosen(app: &mut App, target: &Target) -> bool {
    app.layout()
        .entries
        .iter()
        .flat_map(|entry| &entry.pieces)
        .any(|placed| matches!(&placed.piece, Piece::Chip { target: shown, chosen: true, .. } if shown == target))
}

fn default_output(app: &mut App) -> Option<String> {
    app.layout()
        .entries
        .iter()
        .find(|entry| entry.is_default)
        .map(|entry| entry.label.clone())
}

/// Held rows suppress background updates while the pointer rests, so user-initiated
/// Mono, Stereo, and Refresh responses must still update the view immediately.
#[test]
fn mono_chosen_under_a_resting_pointer_is_shown_at_once() {
    let mut machine = Machine::new();
    let mut app = recorded_window(&machine);
    assert_eq!(
        default_output(&mut app).as_deref(),
        Some("Built-in Speakers")
    );
    let mono = Target::Mono(0, true);
    let stereo = Target::Mono(0, false);
    assert!(chosen(&mut app, &stereo));

    click_and_rest(&mut app, &mono);
    answer(&mut app, &mut machine);
    assert!(listening::mono_output(&machine.world().outputs, SPEAKERS).is_some());
    assert_shows(&labels(&mut app), "Mono listening");
    assert!(chosen(&mut app, &mono), "Mono is shown taken");
    assert_eq!(
        default_output(&mut app).as_deref(),
        Some("Mono listening"),
        "the mono output plays by default, and its panel says so"
    );

    click_and_rest(&mut app, &stereo);
    answer(&mut app, &mut machine);
    assert!(listening::mono_output(&machine.world().outputs, SPEAKERS).is_none());
    assert!(
        !labels(&mut app)
            .iter()
            .any(|label| label.contains("Mono listening")),
        "the mono output is gone from the page"
    );
    assert!(chosen(&mut app, &stereo), "Stereo is shown taken again");
    assert_eq!(
        default_output(&mut app).as_deref(),
        Some("Built-in Speakers")
    );

    // A change nobody on this page asked for waits for the pointer to leave,
    // but Refresh shows it.
    let order = Order::named_in(
        &machine.world(),
        0,
        Command::Mono {
            output: 0,
            enabled: true,
        },
    )
    .unwrap();
    let elsewhere = machine.carry_out(&order);
    for update in elsewhere {
        app.describes(update);
    }
    assert!(
        chosen(&mut app, &stereo),
        "a background change keeps the rows under the pointer still"
    );
    click_and_rest(&mut app, &Target::Reread);
    answer(&mut app, &mut machine);
    assert!(
        chosen(&mut app, &mono),
        "Refresh shows the machine as it is"
    );
}

fn picture(app: &mut App) -> Vec<u8> {
    let (width, height) = (theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
    let mut pixels = vec![0; usize::try_from(width * height * 4).unwrap()];
    let mut canvas = seeddesk_app_drawing::canvas::Canvas::new(&mut pixels, width, height, 1);
    app.draw(&mut canvas);
    pixels
}

#[test]
fn two_takes_draw_the_same_page_and_not_the_missing_server() {
    let one = picture(&mut recorded_window(&Machine::new()));
    let other = picture(&mut recorded_window(&Machine::new()));
    assert!(one == other, "two takes draw the same outputs");

    let mut nothing = App::new(Text::new().expect("the compiled-in font"));
    nothing.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
    nothing.describes(Update::Gone(crate::service_locale::deferred(
        "There is no sound server answering.",
        &[],
    )));
    assert!(
        picture(&mut nothing) != one,
        "a recording does not draw the page of a machine without a sound server"
    );

    let inputs = |machine: &Machine| {
        let mut app = recorded_window(machine);
        app.key(Press::Letter('4'), false);
        picture(&mut app)
    };
    let mut plugged = Machine::new();
    plugged.plug(&[desk_microphone()]);
    let mut again = Machine::new();
    again.plug(&[desk_microphone()]);
    assert!(
        inputs(&plugged) == inputs(&again),
        "two takes draw the same inputs"
    );
}
