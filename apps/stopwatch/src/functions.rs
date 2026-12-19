//! App-call functions exposed to Mutator beyond commands and buttons (which the shell already
//! surfaces from the command table and window inventory):
//! full window state reading and single-lap lookup.

use seeddesk_app_window::app_calls::{Answer, Call, Field, Function, Type};
use serde::Serialize;

use crate::app::App;
use crate::model::Countdown;

pub const READING: &str = "reading";
pub const LAP: &str = "lap";

/// The most laps a reading lists: the latest ones.
const MAX_LISTED: u32 = 1024;
const MAX_NAME: u32 = 256;

fn field(name: &str, description: &str, kind: Type) -> Field {
    Field {
        name: name.into(),
        description: description.into(),
        kind,
        optional: false,
    }
}

fn milliseconds() -> Type {
    Type::integer(Some(0), None)
}

pub fn declared() -> Vec<Function> {
    let countdown = Type::Record {
        fields: vec![
            field(
                "name",
                "What the countdown is called.",
                Type::text(MAX_NAME),
            ),
            field(
                "state",
                "Whether it is idle, running, held or ringing.",
                Type::Choice {
                    options: ["idle", "running", "held", "ringing"]
                        .map(String::from)
                        .to_vec(),
                },
            ),
            field("remaining_ms", "How much is still to come.", milliseconds()),
        ],
    };
    vec![
        Function::new(
            READING,
            "Read the stopwatch and every countdown as the window shows them now.",
        )
        .returns(Type::Record {
            fields: vec![
                field(
                    "running",
                    "Whether the stopwatch is counting.",
                    Type::Boolean,
                ),
                field("elapsed_ms", "What the stopwatch reads.", milliseconds()),
                field("lap_count", "How many laps were taken.", milliseconds()),
                field(
                    "laps_ms",
                    "The reading at each of the latest laps, oldest first.",
                    Type::list(milliseconds(), MAX_LISTED),
                ),
                field(
                    "countdowns",
                    "Every countdown, in the order they are listed.",
                    Type::list(countdown, MAX_LISTED),
                ),
            ],
        }),
        Function::new(
            LAP,
            "Read how long one lap took and what the stopwatch read at its end.",
        )
        .parameter(
            "number",
            "Which lap, counting from one.",
            Type::integer(Some(1), None),
        )
        .returns(Type::Record {
            fields: vec![
                field("number", "Which lap this is.", Type::integer(Some(1), None)),
                field("split_ms", "How long the lap took.", milliseconds()),
                field(
                    "total_ms",
                    "What the stopwatch read when it was taken.",
                    milliseconds(),
                ),
            ],
        }),
    ]
}

#[derive(Serialize)]
struct Reading {
    running: bool,
    elapsed_ms: u64,
    lap_count: usize,
    laps_ms: Vec<u64>,
    countdowns: Vec<CountdownReading>,
}

#[derive(Serialize)]
struct CountdownReading {
    name: String,
    state: &'static str,
    remaining_ms: u64,
}

#[derive(Serialize)]
struct LapReading {
    number: usize,
    split_ms: u64,
    total_ms: u64,
}

pub fn call(app: &App, call: &Call) -> Answer {
    match call.name() {
        READING => {
            let watch = &app.session.stopwatch;
            let skipped = watch.laps.len().saturating_sub(MAX_LISTED as usize);
            Answer::value(Reading {
                running: watch.is_running(),
                elapsed_ms: watch.elapsed_at(app.now),
                lap_count: watch.laps.len(),
                laps_ms: watch.laps[skipped..].to_vec(),
                countdowns: app
                    .session
                    .countdowns
                    .iter()
                    .take(MAX_LISTED as usize)
                    .map(|timer| CountdownReading {
                        name: timer.label().chars().take(MAX_NAME as usize).collect(),
                        state: match timer.countdown {
                            Countdown::Idle => "idle",
                            Countdown::Running(_) => "running",
                            Countdown::Held(_) => "held",
                            Countdown::Ringing(_) => "ringing",
                        },
                        remaining_ms: timer.countdown.remaining_at(app.now),
                    })
                    .collect(),
            })
        }
        LAP => {
            let laps = &app.session.stopwatch.laps;
            let number = call.integer("number").unwrap_or(0) as usize;
            let Some(&total) = number.checked_sub(1).and_then(|index| laps.get(index)) else {
                return Answer::refused(format!(
                    "There is no lap {number}: {} laps were taken.",
                    laps.len()
                ));
            };
            let before = number
                .checked_sub(2)
                .and_then(|index| laps.get(index))
                .copied()
                .unwrap_or(0);
            Answer::value(LapReading {
                number,
                split_ms: total.saturating_sub(before),
                total_ms: total,
            })
        }
        _ => Answer::unknown(call),
    }
}

#[cfg(test)]
mod tests {
    use crate::fixture;
    use seeddesk_app_window::app_calls::{Description, Outcome, Reply, Request, Type};
    use serde_json::json;

    #[track_caller]
    fn call(window: &mut fixture::Window, request: &Request) -> Reply {
        window.app_call(request).expect("answered at once").reply
    }

    #[track_caller]
    fn describe(window: &mut fixture::Window) -> Description {
        let reply = call(window, &Request::Describe);
        assert_eq!(reply.outcome, Outcome::Done);
        reply.description.expect("a description")
    }

    #[track_caller]
    fn call_fn(window: &mut fixture::Window, name: &str, arguments: serde_json::Value) -> Reply {
        call(
            window,
            &Request::Function {
                function: name.into(),
                arguments: arguments.as_object().unwrap().clone(),
            },
        )
    }

    #[test]
    fn a_shared_window_describes_its_commands_buttons_and_functions() {
        let mut window = fixture::window(fixture::lapped("calls-describe", 3));
        let description = describe(&mut window);
        description.validate().unwrap();
        let names = description
            .functions
            .iter()
            .map(|function| function.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, [super::READING, super::LAP]);
        assert!(description
            .commands
            .iter()
            .any(|command| command.enabled && command.name == "Lap"));
        assert!(
            description
                .controls
                .iter()
                .any(|control| control.label == "Lap" && control.enabled),
            "{:#?}",
            description.controls
        );
        let lap = description.function(super::LAP).unwrap();
        assert_eq!(lap.parameters[0].kind, Type::integer(Some(1), None));
    }

    #[test]
    fn functions_answer_with_what_the_window_shows() {
        let mut window = fixture::window(fixture::lapped("calls-reading", 3));
        let reading = call_fn(&mut window, super::READING, json!({}));
        assert_eq!(reading.outcome, Outcome::Done);
        assert_eq!(reading.value["running"], true);
        assert_eq!(reading.value["lap_count"], 3);
        assert_eq!(reading.value["laps_ms"], json!([4250, 8500, 12750]));
        assert_eq!(reading.value["countdowns"][0]["state"], "idle");

        let second = call_fn(&mut window, super::LAP, json!({"number": 2}));
        assert_eq!(
            second.value,
            json!({"number": 2, "split_ms": 4250, "total_ms": 8500})
        );

        // Arguments are checked against the declaration before the app sees
        // them, and an out-of-range lap is the app's own refusal.
        let typed = call_fn(&mut window, super::LAP, json!({"number": "two"}));
        assert_eq!(typed.outcome, Outcome::Refused);
        assert!(typed.message.contains("whole number"), "{}", typed.message);
        let missing = call_fn(&mut window, super::LAP, json!({"number": 9}));
        assert_eq!(missing.outcome, Outcome::Refused);
        assert!(missing.message.contains("no lap 9"));
        let unknown = call_fn(&mut window, "pause_time", json!({}));
        assert_eq!(unknown.outcome, Outcome::Refused);
    }

    #[test]
    fn commands_and_buttons_run_through_their_ordinary_paths() {
        let mut window = fixture::window(fixture::lapped("calls-commands", 1));
        let description = describe(&mut window);
        let lap = description
            .commands
            .iter()
            .find(|command| command.name == "Lap")
            .unwrap()
            .command;
        let ran = call(&mut window, &Request::Command { command: lap });
        assert_eq!(ran.outcome, Outcome::Done, "{}", ran.message);
        fixture::pump(&mut window.app_mut().app);
        assert_eq!(window.app_mut().session.stopwatch.laps.len(), 2);

        let button = description
            .controls
            .iter()
            .find(|control| control.label == "Lap")
            .unwrap()
            .clone();
        let stale = call(
            &mut window,
            &Request::Press {
                control: button.control.clone(),
                revision: "0000000000000000".into(),
            },
        );
        assert_eq!(stale.outcome, Outcome::Refused);
        assert!(stale.message.contains("changed"));
        let pressed = call(
            &mut window,
            &Request::Press {
                control: button.control,
                revision: button.revision,
            },
        );
        assert_eq!(pressed.outcome, Outcome::Done, "{}", pressed.message);
        fixture::pump(&mut window.app_mut().app);
        assert_eq!(window.app_mut().session.stopwatch.laps.len(), 3);

        let missing = call(&mut window, &Request::Command { command: 999_999 });
        assert_eq!(missing.outcome, Outcome::Refused);
    }

    #[test]
    fn a_preset_chip_is_pressed_by_its_stable_identity() {
        let mut app = fixture::app("calls-preset");
        app.tab = crate::app::Tab::Countdown;
        let mut window = fixture::window(app);
        let description = describe(&mut window);
        // The countdown's settings are described on the shared layout layer,
        // which gives each chip an identity of its own rather than a number
        // standing for where it happens to be.
        let chip = description
            .controls
            .iter()
            .find(|control| control.control == "countdown-preset-2")
            .unwrap_or_else(|| panic!("{:#?}", description.controls))
            .clone();
        assert_eq!(chip.label, "5 min");
        assert!(chip.enabled);
        let pressed = call(
            &mut window,
            &Request::Press {
                control: chip.control,
                revision: chip.revision,
            },
        );
        assert_eq!(pressed.outcome, Outcome::Done, "{}", pressed.message);
        fixture::pump(&mut window.app_mut().app);
        assert_eq!(
            window.app_mut().app.countdown().total(),
            crate::app::PRESETS[2].1
        );
    }
}
