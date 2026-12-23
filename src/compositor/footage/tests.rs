use super::background::Half;
use super::keyboard::{self, Keyboard};
use super::player;
use super::script::{self, Action, App, Button, Ease, Target};
use std::time::Duration;

fn action_items(script: &script::Script) -> Vec<&Action> {
    script.actions.iter().map(|action| &action.item).collect()
}

#[track_caller]
fn assert_parse_error(text: &str, line: Option<usize>, fragment: &str) {
    let error = script::parse(text).expect_err(text);
    if let Some(expected_line) = line {
        assert_eq!(error.line, expected_line, "{text}: {error}");
        assert!(error.message.contains(fragment), "{text}: {error}");
    } else {
        let message = error.to_string();
        assert!(message.contains(fragment), "{text}: {message}");
    }
}

#[track_caller]
fn assert_parse_errors(prefix: &str, cases: &[(&str, &str)]) {
    for &(suffix, fragment) in cases {
        assert_parse_error(&format!("{prefix}{suffix}"), None, fragment);
    }
}

#[track_caller]
fn assert_parse_errors_at(prefix: &str, cases: &[(&str, usize, &str)]) {
    for &(suffix, line, fragment) in cases {
        assert_parse_error(&format!("{prefix}{suffix}"), Some(line), fragment);
    }
}

fn parse_and_record(text: &str) -> (script::Script, player::Recording) {
    let script = script::parse(text).unwrap();
    let recording = player::record(&script, text, None).unwrap();
    (script, recording)
}

fn mark_frame(sidecar: &serde_json::Value, name: &str) -> usize {
    sidecar["marks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == name)
        .unwrap()["frame"]
        .as_u64()
        .unwrap() as usize
}

fn layout_for_frame(sidecar: &serde_json::Value, frame: usize) -> &serde_json::Value {
    let layout = sidecar["frames"][frame]["layout"].as_u64().unwrap() as usize;
    &sidecar["layouts"][layout]
}

#[test]
fn a_script_reads_its_scene_and_its_actions_in_order() {
    let script = script::parse(
        r#"
# A short demo.
display 1080x1920@60 scale 150
theme original
text-size 130
reduced-motion on
app calculator notepad
seed 7
file Documents/Plan.txt <<END
first line
  second line
END
mark start
key ctrl+shift+t
type "Hello, \"world\"!" cadence 80ms
glide control button "7" in calculator offset 2,-3 over 600ms ease out
click 100,200
double-click window "Notepad"
drag 300.5,400 ease bezier(0.2,0,0.1,1)
wait 1.5s
wait for control menu_item "Calculator" within 3s
"#,
    )
    .unwrap();
    assert_eq!(
        (
            script.display.width,
            script.display.height,
            script.display.refresh_hz,
            script.display.scale_percent
        ),
        (1080, 1920, 60, 150)
    );
    assert_eq!(script.seed, 7);
    let built_in = |id: &str| App {
        id: id.to_owned(),
        repository: None,
    };
    assert_eq!(script.apps, [built_in("calculator"), built_in("notepad")]);
    assert_eq!(script.keyboard.layout, "us");
    assert_eq!(
        script.files,
        [(
            "Documents/Plan.txt".to_owned(),
            "first line\n  second line\n".to_owned()
        )]
    );
    assert_eq!(
        script.appearance,
        [
            ("theme".to_owned(), serde_json::json!("original")),
            ("text_size".to_owned(), serde_json::json!(130)),
            ("reduced_motion".to_owned(), serde_json::json!(true)),
        ]
    );
    let actions = action_items(&script);
    assert_eq!(actions[0], &Action::Mark("start".into()));
    let Action::Key(chord) = actions[1] else {
        panic!("{:?}", actions[1]);
    };
    assert_eq!(chord.modifiers, [keyboard::LEFT_CTRL, keyboard::LEFT_SHIFT]);
    assert_eq!(chord.key, 20);
    assert_eq!(
        actions[2],
        &Action::Type {
            text: "Hello, \"world\"!".into(),
            cadence: Duration::from_millis(80)
        }
    );
    assert_eq!(
        actions[3],
        &Action::Glide {
            target: Target::Control {
                role: "button".into(),
                label: "7".into(),
                within: Some("calculator".into()),
                offset: (2.0, -3.0),
            },
            over: Some(Duration::from_millis(600)),
            ease: Ease::OUT,
        }
    );
    assert_eq!(
        actions[4],
        &Action::Click {
            target: Some(Target::Point { x: 100.0, y: 200.0 }),
            button: Button::Primary,
            count: 1
        }
    );
    assert!(matches!(
        actions[5],
        Action::Click { target: Some(Target::Window { title, .. }), count: 2, .. } if title == "Notepad"
    ));
    assert!(matches!(actions[6], Action::Drag { .. }));
    assert_eq!(actions[7], &Action::Wait(Duration::from_millis(1500)));
    assert_eq!(
        actions[8],
        &Action::WaitFor {
            target: Target::Control {
                role: "menu_item".into(),
                label: "Calculator".into(),
                within: None,
                offset: (0.0, 0.0)
            },
            within: Duration::from_secs(3)
        }
    );
    // Lines are numbered as the person wrote them, blank ones included.
    assert_eq!(script.actions[0].line, 13);
}

/// A script names its apps, SeedDesk's own by id and a repository's with the
/// repository it comes from, each once.
#[test]
fn a_repositorys_app_is_named_with_its_repository() {
    let script = script::parse(
        "display 640x480@30\napp calculator repository:demo:notes repository:demo:notes\nwait 1s\n",
    )
    .unwrap();
    assert_eq!(
        script.apps,
        [
            App {
                id: "calculator".into(),
                repository: None,
            },
            App {
                id: "notes".into(),
                repository: Some("demo".into()),
            },
        ]
    );
}

#[test]
fn a_background_half_starts_from_its_footage_build_with_its_channels() {
    let executables = std::collections::BTreeMap::from([(
        "driver".to_owned(),
        std::path::PathBuf::from("/builds/driver"),
    )]);
    let home = std::path::Path::new("/tmp/seeddesk/home");
    let half = Half::of("driver", &["device-controls".to_owned()], &executables).unwrap();
    assert_eq!(half.program, std::path::Path::new("/builds/driver"));
    assert_eq!(
        half.command(home),
        (
            vec!["--seeddesk-background".to_owned()],
            vec![
                ("HOME", home.to_path_buf()),
                (
                    "SEEDDESK_APP_IPC_DIR",
                    home.join(".local/state/seeddesk/app-ipc")
                ),
            ]
        )
    );
    let quiet = Half::of("driver", &[], &executables).unwrap();
    assert_eq!(quiet.command(home).1, vec![("HOME", home.to_path_buf())]);
    let refused = Half::of("absent", &[], &executables).unwrap_err();
    assert!(format!("{refused:#}").contains("no footage build of absent"));
}

#[test]
fn a_layouts_keys_type_what_its_keymap_says() {
    let us = Keyboard::of("us", "").unwrap();
    let strokes = |keyboard: &Keyboard, text: &str| {
        text.chars()
            .map(|character| {
                let stroke = keyboard.typed(character).unwrap();
                (stroke.key, stroke.modifiers())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        strokes(&us, "aZ1!_?~"),
        [
            (30, vec![]),
            (44, vec![42]),
            (2, vec![]),
            (2, vec![42]),
            (12, vec![42]),
            (53, vec![42]),
            (41, vec![42]),
        ]
    );
    assert!(us.typed('ö').is_none());
    assert_eq!(
        strokes(&us, " \n\t"),
        [(57, vec![]), (28, vec![]), (15, vec![])]
    );

    let german = Keyboard::of("de", "").unwrap();
    // Y and Z trade places, umlauts have keys of their own, ß is beside the
    // zero, and `@`, `€` and `{` need AltGr.
    assert_eq!(
        strokes(&german, "zyÖßüÄ"),
        [
            (21, vec![]),
            (44, vec![]),
            (39, vec![42]),
            (12, vec![]),
            (26, vec![]),
            (40, vec![42]),
        ]
    );
    assert_eq!(
        strokes(&german, "@€{"),
        [(16, vec![100]), (18, vec![100]), (8, vec![100])]
    );
    // A chord's letter is on the key the layout has it on, and a character
    // the layout shifts brings its Shift along.
    assert_eq!(german.named("z"), Some((21, vec![])));
    assert_eq!(german.named("/"), Some((8, vec![42])));
    // A dead key types nothing by itself.
    assert!(german.typed('^').is_none());
    assert!(Keyboard::of("de", "nodeadkeys")
        .unwrap()
        .typed('^')
        .is_some());
}

/// The scripts the manual points to keep reading as the recorder reads them.
#[test]
fn the_example_scripts_read() {
    for (name, text) in [
        (
            "desktop",
            include_str!("../../../footage/examples/desktop.footage"),
        ),
        (
            "calculator",
            include_str!("../../../footage/examples/calculator.footage"),
        ),
        (
            "mutator",
            include_str!("../../../footage/examples/mutator.footage"),
        ),
        (
            "notepad",
            include_str!("../../../footage/examples/notepad.footage"),
        ),
        (
            "spaceship",
            include_str!("../../../footage/examples/spaceship.footage"),
        ),
        (
            "theme-artwork",
            include_str!("../../../footage/examples/theme-artwork.footage"),
        ),
    ] {
        let script = script::parse(text).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(!script.actions.is_empty(), "{name} does something");
    }
}

/// A mixed chat names the model of each answer, in its messages and its
/// replies, which become its members; a chat names the coordinator that
/// started it.
#[test]
fn mixed_chats_and_coordinated_chats_read() {
    let script = script::parse(
        "display 1280x720@30\n\
         app mutator\n\
         chat \"Team\" mixed <<END\n\
         you: Who reviews?\n\
         agent claude-opus55: Codex does.\n\
         END\n\
         chat \"Child\" model codex-sol parent \"Team\" <<END\n\
         END\n\
         reply \"Team\" \"Reviewed.\" model codex-sol\n",
    )
    .unwrap();
    let team = &script.chats[0];
    assert!(team.mixed);
    assert_eq!(team.model, None);
    assert_eq!(team.messages[1].model.as_deref(), Some("claude-opus55"));
    assert_eq!(team.members, ["claude-opus55", "codex-sol"]);
    assert_eq!(script.chats[1].parent.as_deref(), Some("Team"));
    assert_eq!(
        script.actions[0].item,
        Action::Reply {
            chat: "Team".into(),
            text: "Reviewed.".into(),
            cadence: Duration::from_millis(60),
            model: Some("codex-sol".into()),
        }
    );
    assert_parse_errors(
        "display 1280x720@30\napp mutator\n",
        &[
            (
                "chat \"T\" mixed <<END\nagent: Hi\nEND\n",
                "names its model",
            ),
            (
                "chat \"T\" <<END\nagent codex-sol: Hi\nEND\n",
                "only a mixed chat's answers",
            ),
            (
                "chat \"T\" mixed <<END\nEND\nreply \"T\" \"Hi\"\n",
                "names the model that answers",
            ),
            (
                "chat \"T\" <<END\nEND\nreply \"T\" \"Hi\" model codex-sol\n",
                "only a mixed chat's `reply`",
            ),
            (
                "chat \"T\" parent \"Nobody\" <<END\nEND\n",
                "none is called \"Nobody\"",
            ),
            (
                "chat \"T\" mixed model codex-sol <<END\nEND\n",
                "[model KEY | mixed]",
            ),
        ],
    );
}

/// Tests chat header offers and app-diff builds: Try launches the newest diff build, numbered from
/// 1 in script order to match make footage.
#[test]
fn offers_and_changes_read_and_a_loaded_preview_starts_the_changed_app() {
    let script = script::parse(
        "display 1280x720@30\n\
         app calculator notepad mutator\n\
         chat \"Green\" model claude-opus55 <<END\n\
         END\n\
         new-chat \"Blue\" model claude-opus55\n\
         change \"Green\" calculator <<END\n\
         --- a/src/paint.rs\n\
         +++ b/src/paint.rs\n\
         @@ -1 +1 @@\n\
         -grey\n\
         +green\n\
         END\n\
         change \"Blue\" calculator <<END\n\
         @@ -1 +1 @@\n\
         END\n\
         change \"Blue\" notepad <<END\n\
         @@ -1 +1 @@\n\
         END\n\
         offer \"Green\" try\n\
         offer \"Blue\" approve\n\
         offer \"Green\" none\n",
    )
    .unwrap();
    let changes: Vec<(&str, &str)> = script
        .changes
        .iter()
        .map(|change| (change.chat.as_str(), change.app.as_str()))
        .collect();
    assert_eq!(
        changes,
        [
            ("Green", "calculator"),
            ("Blue", "calculator"),
            ("Blue", "notepad")
        ]
    );
    assert_eq!(
        action_items(&script),
        [
            &Action::Offer {
                chat: "Green".into(),
                offer: script::Offer::Try,
            },
            &Action::Offer {
                chat: "Blue".into(),
                offer: script::Offer::Approve,
            },
            &Action::Offer {
                chat: "Green".into(),
                offer: script::Offer::Nothing,
            },
        ]
    );
    let loaded = |titles: &[&str]| {
        titles
            .iter()
            .map(|title| title.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(player::changed_build(&script, "calculator", &[]), None);
    assert_eq!(
        player::changed_build(&script, "calculator", &loaded(&["Green"])),
        Some(1)
    );
    assert_eq!(
        player::changed_build(&script, "calculator", &loaded(&["Green", "Blue"])),
        Some(2)
    );
    assert_eq!(
        player::changed_build(&script, "notepad", &loaded(&["Green"])),
        None
    );
    assert_eq!(
        player::changed_build(&script, "notepad", &loaded(&["Blue"])),
        Some(3)
    );
    assert!(player::changed_footage_executable("calculator", 2)
        .ends_with("target/seeddesk-app-targets/calculator-footage-change-2/release/calculator"));
    assert_parse_errors(
        "display 1280x720@30\napp calculator mutator\nchat \"Green\" <<END\nEND\n",
        &[
            ("offer \"Green\" merge\n", "`try`, `approve`, `untested` or `none`"),
            ("offer \"Green\" try \"src/lib.rs\"\n", "write `offer"),
            ("offer \"Nobody\" try\n", "no `chat`, `new-chat` or `review-pr` sets up \"Nobody\""),
            ("change \"Green\" paint <<END\n@@ -1 +1 @@\nEND\n", "paint is none"),
            ("change \"Green\" mutator <<END\n@@ -1 +1 @@\nEND\n", "mutator is none"),
            (
                "change \"Nobody\" calculator <<END\n@@ -1 +1 @@\nEND\n",
                "no `chat`, `new-chat` or `review-pr` sets up \"Nobody\"",
            ),
            ("change \"Green\" calculator <<END\nno diff\nEND\n", "unified diff"),
            ("change \"Green\" calculator <<END\n@@ -1 +1 @@\n", "never reaches `END`"),
            (
                "change \"Green\" calculator <<END\n@@ -1 +1 @@\nEND\nchange \"Green\" calculator <<END\n@@ -1 +1 @@\nEND\n",
                "already changes calculator",
            ),
        ],
    );
    assert_parse_error(
        "display 1280x720@30\napp calculator\nchange \"Green\" calculator <<END\n@@ -1 +1 @@\nEND\n",
        None,
        "declare `app mutator`",
    );
}

/// Tests gate lifecycle, Merge untested offers, queueing, and landing; enforces that a gate ends
/// only after running and its job counts sum consistently.
#[test]
fn gates_queues_landings_and_untested_offers_read() {
    let script = script::parse(
        "display 1280x720@30\n\
         app mutator\n\
         chat \"Green\" model claude-opus55 <<END\n\
         END\n\
         gate \"Green\" running\n\
         gate \"Green\" running jobs 3/12 running 2\n\
         gate \"Green\" failed\n\
         gate \"Green\" running running 1 jobs 0/4\n\
         gate \"Green\" passed\n\
         offer \"Green\" untested \"src/compositor/mod.rs\"\n\
         offer \"Green\" untested\n\
         queued \"Green\"\n\
         landed \"Green\"\n\
         landed \"Green\" restart\n",
    )
    .unwrap();
    let gate = |gate| Action::Gate {
        chat: "Green".into(),
        gate,
    };
    let jobs = |passed, total, running| {
        Some(script::GateJobs {
            passed,
            total,
            running,
        })
    };
    assert_eq!(
        action_items(&script),
        [
            &gate(script::Gate::Running(None)),
            &gate(script::Gate::Running(jobs(3, 12, 2))),
            &gate(script::Gate::Failed),
            &gate(script::Gate::Running(jobs(0, 4, 1))),
            &gate(script::Gate::Passed),
            &Action::Offer {
                chat: "Green".into(),
                offer: script::Offer::Untested(Some("src/compositor/mod.rs".into())),
            },
            &Action::Offer {
                chat: "Green".into(),
                offer: script::Offer::Untested(None),
            },
            &Action::Queued {
                chat: "Green".into()
            },
            &Action::Landed {
                chat: "Green".into(),
                restart: false,
            },
            &Action::Landed {
                chat: "Green".into(),
                restart: true,
            },
        ]
    );
    assert_parse_errors(
        "display 1280x720@30\napp mutator\nchat \"Green\" <<END\nEND\n",
        &[
            (
                "gate \"Green\" passed\n",
                "no gate of \"Green\" runs for `gate \"Green\" passed` to end",
            ),
            (
                "gate \"Green\" running\ngate \"Green\" passed\ngate \"Green\" failed\n",
                "`gate \"Green\" running` starts one",
            ),
            (
                "gate \"Green\" waiting\n",
                "`running`, `passed` or `failed`, not `waiting`",
            ),
            (
                "gate \"Green\" passed now\n",
                "write `gate \"CHAT\" running",
            ),
            ("gate \"Green\"\n", "write `gate \"CHAT\" running"),
            (
                "gate \"Green\" running jobs 5/4\n",
                "`jobs 5/4` is no PASSED/TOTAL",
            ),
            (
                "gate \"Green\" running jobs 0/0\n",
                "`jobs 0/0` is no PASSED/TOTAL",
            ),
            (
                "gate \"Green\" running jobs 2/4 running 3\n",
                "3 jobs cannot run when 2 of 4 are left",
            ),
            (
                "gate \"Green\" running running 1\n",
                "`running N` counts jobs of a gate whose `jobs PASSED/TOTAL` it names",
            ),
            (
                "gate \"Green\" running ages 1\n",
                "takes `jobs` and `running`, not `ages`",
            ),
            (
                "gate \"Nobody\" running\n",
                "no `chat`, `new-chat` or `review-pr` sets up \"Nobody\"",
            ),
            ("queued \"Green\" \"Blue\"\n", "write `queued \"CHAT\"`"),
            (
                "landed \"Green\" later\n",
                "write `landed \"CHAT\" [restart]`",
            ),
            ("offer \"Green\" untested \"\"\n", "names a file of at most"),
        ],
    );
    assert_parse_error(
        "display 1280x720@30\napp calculator\nlanded \"Green\"\n",
        None,
        "`app mutator`",
    );
}

/// The browser, the internet and the wait for a page: a script that shows
/// them says it is not frame-exact.
#[test]
fn browser_lines_read() {
    let script = script::parse(
        "display 1280x720@30\n\
         app browser mutator\n\
         internet\n\
         hold for window \"- YouTube\" within 20s\n\
         hold for window \"Example\"\n\
         take-over \"Video\" window containing \"Chrome\" offset 0,-20\n\
         agent-scroll down 4 over 1s\n\
         agent-scroll up 2\n",
    )
    .unwrap();
    assert!(script.internet);
    assert!(!script.exact());
    assert!(script.apps[0].external());
    assert!(!script.apps[1].external());
    assert_eq!(
        action_items(&script),
        [
            &Action::HoldFor {
                title: "- YouTube".into(),
                within: Duration::from_secs(20),
            },
            &Action::HoldFor {
                title: "Example".into(),
                within: Duration::from_secs(30),
            },
            &Action::TakeOver {
                chat: "Video".into(),
                window: Target::Window {
                    title: "Chrome".into(),
                    offset: (0.0, -20.0),
                    containing: true,
                },
                tint: 0,
            },
            &Action::AgentScroll {
                notches: 4,
                over: Duration::from_secs(1),
            },
            &Action::AgentScroll {
                notches: -2,
                over: Duration::from_millis(120),
            },
        ]
    );
    assert!(
        script::parse("display 320x240@30\napp calculator\nwait 1s\n")
            .unwrap()
            .exact()
    );
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("app browser\ninternet now\n", 3, "`internet` takes nothing"),
            ("app browser\nhold for \"A\"\n", 3, "hold for window"),
            (
                "app browser\nhold until window \"A\"\n",
                3,
                "hold for window",
            ),
            (
                "app browser\nhold for window \"A\" over 2s\n",
                3,
                "takes `within`",
            ),
            (
                "app calculator\nhold for window \"A\"\n",
                3,
                "declare `app browser`",
            ),
            ("app browser\nwait 1s\ninternet\n", 4, "internet"),
        ],
    );
}

/// A Quarantine chat names its lens, and a security lens names the code
/// review it is paired with; a Quarantine chat runs alone on one model.
#[test]
fn quarantine_chats_read() {
    let script = script::parse(
        "display 1280x720@30\n\
         app mutator\n\
         chat \"Review: greeting\" model claude-opus55 quarantine code-review <<END\n\
         END\n\
         chat \"Lens: greeting\" model codex-sol quarantine security pair \"Review: greeting\" <<END\n\
         END\n",
    )
    .unwrap();
    assert_eq!(script.chats[0].quarantine.as_deref(), Some("code-review"));
    assert_eq!(script.chats[0].pair, None);
    assert_eq!(script.chats[1].quarantine.as_deref(), Some("security"));
    assert_eq!(script.chats[1].pair.as_deref(), Some("Review: greeting"));
    let prefix = "display 1280x720@30\napp mutator\n";
    assert_parse_errors(
        prefix,
        &[
            (
                "chat \"T\" quarantine legal <<END\nEND\n",
                "`code-review` or `security`",
            ),
            (
                "chat \"T\" mixed quarantine security <<END\nEND\n",
                "runs on one model",
            ),
            (
                "chat \"P\" <<END\nEND\nchat \"T\" quarantine security pair \"P\" <<END\nEND\n",
                "none such is called \"P\"",
            ),
        ],
    );
    assert_parse_errors(
        &format!("{prefix}chat \"Q\" quarantine code-review <<END\nEND\n"),
        &[
            (
                "chat \"T\" pair \"Q\" <<END\nEND\n",
                "only a Quarantine chat is paired",
            ),
            (
                "chat \"A\" quarantine security pair \"Q\" <<END\nEND\n\
                 chat \"B\" quarantine security pair \"Q\" <<END\nEND\n",
                "\"Q\" is paired already",
            ),
        ],
    );
}

#[test]
fn take_over_lines_read() {
    let script = script::parse(
        "display 1280x720@30\n\
         app calculator\n\
         take-over \"Rechnen\" window \"Calculator\" tint 3\n\
         agent-glide 300,200 over 400ms\n\
         agent-click\n\
         agent-click control button \"7 key\" in calculator\n\
         agent-type \"6*7\" cadence 50ms\n\
         agent-key ctrl+a\n\
         take-back\n\
         resume \"Rechnen\"\n",
    )
    .unwrap();
    let actions = action_items(&script);
    assert_eq!(
        actions[0],
        &Action::TakeOver {
            chat: "Rechnen".into(),
            window: Target::Window {
                title: "Calculator".into(),
                offset: (0.0, 0.0),
                containing: false,
            },
            tint: 3,
        }
    );
    assert_eq!(
        actions[1],
        &Action::AgentGlide {
            target: Target::Point { x: 300.0, y: 200.0 },
            over: Some(Duration::from_millis(400)),
        }
    );
    assert_eq!(actions[2], &Action::AgentClick { target: None });
    assert!(matches!(
        actions[3],
        Action::AgentClick {
            target: Some(Target::Control { .. })
        }
    ));
    assert_eq!(
        actions[4],
        &Action::AgentType {
            text: "6*7".into(),
            cadence: Duration::from_millis(50),
        }
    );
    assert!(matches!(actions[5], Action::AgentKey(chord) if chord.spelled == "ctrl+a"));
    assert_eq!(actions[6], &Action::TakeBack { target: None });
    assert_eq!(
        actions[7],
        &Action::Resume {
            chat: "Rechnen".into()
        }
    );
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            (
                "take-over \"A\" window \"B\" tint 8\n",
                2,
                "no tint from 0 to 7",
            ),
            ("take-over \"A\" window \"B\" colour 2\n", 2, "takes `tint`"),
            ("agent-glide 1,2 ease out\n", 2, "takes `over`"),
            ("resume\n", 2, "resume \"CHAT\""),
        ],
    );
}

#[test]
fn mutator_chats_and_their_agents_read() {
    let script = script::parse(
        "display 1280x720@30\n\
         app mutator\n\
         chat \"Clock\" <<END\n\
         you: Add a clock.\n\
         agent: Added:\n\
         the bar shows it.\n\
         END\n\
         chat \"Empty\" <<END\n\
         END\n\
         ask \"Empty\" \"Hello\"\n\
         reply \"Empty\" \"Hi there\" cadence 40ms\n",
    )
    .unwrap();
    assert_eq!(script.chats.len(), 2);
    assert_eq!(script.chats[0].title, "Clock");
    let messages = &script.chats[0].messages;
    assert_eq!(
        (messages[0].from.as_str(), messages[0].text.as_str()),
        ("you", "Add a clock.")
    );
    assert_eq!(
        (messages[1].from.as_str(), messages[1].text.as_str()),
        ("agent", "Added:\nthe bar shows it.")
    );
    assert!(script.chats[1].messages.is_empty());
    assert_eq!(
        script.actions[1].item,
        Action::Reply {
            chat: "Empty".into(),
            text: "Hi there".into(),
            cadence: Duration::from_millis(40),
            model: None,
        }
    );
}

#[test]
fn script_mistakes_name_their_line() {
    assert_parse_errors_at(
        "",
        &[
            ("wait 1s", 1, "names its display"),
            ("display 1920x1080@60 scale 110", 1, "steps of 25%"),
        ],
    );
    assert_parse_errors_at(
        "display 1920x1080@60\n",
        &[
            (
                "app calculator\nchat \"A\" <<END\nEND\nwait 1s",
                1,
                "declare `app mutator`",
            ),
            (
                "app mutator\nask \"Nobody\" \"Hello\"",
                3,
                "no `chat`, `new-chat` or `review-pr` sets up",
            ),
            (
                "app mutator\nchat \"A\" <<END\nhello\nEND",
                4,
                "begins `you:` or `agent:`",
            ),
            ("wait soon", 2, "no duration"),
            ("wait 1s\nseed 3", 3, "before the first action"),
            (
                "app mutator\nnew-chat \"A\" model\nwait 1s",
                3,
                "model KEY`",
            ),
            (
                "app mutator\nchat \"A\" <<END\nEND\nnew-chat \"A\" model claude-opus55",
                5,
                "already called",
            ),
            (
                "app mutator\nprogress \"Nobody\" \"Reading\"",
                3,
                "no `chat`, `new-chat` or `review-pr` sets up",
            ),
            (
                "app mutator\nchat \"A\" <<END\nEND\nreply \"A\" <<END\nnever closed",
                5,
                "never reaches",
            ),
            ("mark failed", 2, "names the picture"),
            ("wait 1s\ntheme", 3, "theme NAME"),
            ("type \"ü\"", 2, "cannot type"),
            ("app spreadsheet", 2, "no adapter"),
            ("app repository:demo", 2, "repository:NAME:ID"),
            ("app repository:demo:calculator", 2, "SeedDesk's own"),
            (
                "app repository:one:notes repository:two:notes",
                2,
                "cannot be told apart",
            ),
            ("keyboard de\nkeyboard us", 3, "named once"),
            (
                "keyboard nowhere-at-all",
                2,
                "no keyboard layout nowhere-at-all",
            ),
            ("keyboard de\ntype \"日\"", 3, "the de keyboard cannot type"),
            ("wait 1s\nkeyboard de", 3, "before the first action"),
            ("key hyper+a", 2, "no modifier"),
            ("file ../x <<END\nEND", 2, "plain path"),
            ("file x <<END\nnever closed", 2, "never reach"),
            ("click 1,2 over 3s", 2, "takes no `over`"),
            ("type \"open", 2, "never closed"),
        ],
    );
}

#[test]
fn durations_convert_units_before_checking_the_bound_and_check_script_validates_syntax() {
    let millis = script::parse("display 640x480@30\nwait 4700ms\n").unwrap();
    let seconds = script::parse("display 640x480@30\nwait 4.7s\n").unwrap();
    assert_eq!(
        action_items(&millis),
        [&Action::Wait(Duration::from_millis(4700))]
    );
    assert_eq!(action_items(&millis), action_items(&seconds));

    let boundary = script::parse(
        "display 640x480@30\nwait 0ms\nwait 0s\nwait 5500ms\nwait 3600000ms\nwait 3600s\n",
    )
    .unwrap();
    assert_eq!(
        action_items(&boundary),
        [
            &Action::Wait(Duration::ZERO),
            &Action::Wait(Duration::ZERO),
            &Action::Wait(Duration::from_millis(5500)),
            &Action::Wait(Duration::from_secs(3600)),
            &Action::Wait(Duration::from_secs(3600)),
        ]
    );

    let over_seconds = script::parse("display 640x480@30\nwait 3601s\n").unwrap_err();
    assert_eq!(over_seconds.line, 2);
    let rendered_seconds = over_seconds.to_string();
    for fragment in ["line 2:", "3601s", "0s to 3600s"] {
        assert!(rendered_seconds.contains(fragment), "{rendered_seconds}");
    }

    let over_millis = script::parse("display 640x480@30\nwait 1s\nwait 3600001ms\n").unwrap_err();
    assert_eq!(over_millis.line, 3);
    let rendered_millis = over_millis.to_string();
    for fragment in ["line 3:", "3600001ms", "3600.001s", "0s to 3600s"] {
        assert!(rendered_millis.contains(fragment), "{rendered_millis}");
    }

    let negative = script::parse("display 640x480@30\nwait -500ms\n").unwrap_err();
    assert_eq!(negative.line, 2);
    let rendered_negative = negative.to_string();
    for fragment in ["line 2:", "-500ms", "-0.5s", "0s to 3600s"] {
        assert!(rendered_negative.contains(fragment), "{rendered_negative}");
    }

    assert_parse_errors_at(
        "display 640x480@30\n",
        &[
            ("wait NaNs", 2, "no duration"),
            ("wait infs", 2, "no duration"),
            ("wait 5min", 2, "no duration"),
        ],
    );

    let directory = tempfile::tempdir().unwrap();
    let script_path = directory.path().join(player::SCRIPT_FILE);
    seeddesk_atomic_file::write(&script_path, "display 640x480@30\nwait 4700ms\nwait 4.7s\n")
        .unwrap();
    let checked = super::check_script_in(directory.path()).unwrap();
    assert_eq!(
        action_items(&checked),
        [
            &Action::Wait(Duration::from_millis(4700)),
            &Action::Wait(Duration::from_millis(4700)),
        ]
    );
    seeddesk_atomic_file::write(
        &script_path,
        "display 640x480@30\nwait 1s\nwait 3600001ms\n",
    )
    .unwrap();
    let invalid = super::check_script_in(directory.path()).unwrap_err();
    assert_eq!(invalid.line, 3);
    assert!(invalid.to_string().contains("3600.001s"), "{invalid}");
}
#[test]
fn chat_models_new_chats_progress_and_long_replies_read() {
    let script = script::parse(
        "display 1280x720@30\n\
         app mutator\n\
         chat \"Opus\" model claude-opus55 <<END\n\
         END\n\
         chat \"Codex\" <<END\n\
         END\n\
         new-chat \"Spaceship\" model claude-opus55\n\
         progress \"Spaceship\" \"Reading the themes\"\n\
         progress \"Spaceship\" \"Reading the themes and skins\" update\n\
         reply \"Spaceship\" <<END cadence 40ms\n\
         First line.\n\
         \n\
         - a point\n\
         END\n\
         reply \"Opus\" \"Short\"\n",
    )
    .unwrap();
    assert_eq!(script.chats[0].model.as_deref(), Some("claude-opus55"));
    assert_eq!(script.chats[0].line, 3);
    assert_eq!(script.chats[1].model, None);
    assert_eq!(script.new_chats.len(), 1);
    assert_eq!(
        (
            script.new_chats[0].title.as_str(),
            script.new_chats[0].model.as_str(),
            script.new_chats[0].line
        ),
        ("Spaceship", "claude-opus55", 7)
    );
    let actions = action_items(&script);
    assert_eq!(
        actions[0],
        &Action::Progress {
            chat: "Spaceship".into(),
            text: "Reading the themes".into(),
            update: false,
        }
    );
    assert_eq!(
        actions[1],
        &Action::Progress {
            chat: "Spaceship".into(),
            text: "Reading the themes and skins".into(),
            update: true,
        }
    );
    assert_eq!(
        actions[2],
        &Action::Reply {
            chat: "Spaceship".into(),
            text: "First line.\n\n- a point".into(),
            cadence: Duration::from_millis(40),
            model: None,
        }
    );
    // The line after the reply's `END` is numbered as the person wrote it.
    assert_eq!(script.actions[3].line, 15);
}

#[test]
fn legacy_theme_permissions_are_checked_but_do_not_change_the_recording() {
    let text = "display 640x480@30\n\
                theme sci-fi\n\
                theme-permission sci-fi read_pointer\n\
                appearance screen_effects true\n\
                wait 1s\n";
    // Keep the blank line so the following actions retain their source locations.
    let plain = text.replace("theme-permission sci-fi read_pointer", "");
    assert_eq!(script::parse(&plain).unwrap(), script::parse(text).unwrap());
    assert_parse_errors_at(
        "display 640x480@30\n",
        &[
            ("theme-permission sci-fi", 2, "NAME RIGHT"),
            (
                "theme-permission sci-fi read_pointer read_screen",
                2,
                "NAME RIGHT",
            ),
            (
                "theme-permission sci-fi unknown",
                2,
                "unknown theme permission",
            ),
            ("theme-permission sci-fi read_screen", 2, "uses"),
            ("theme-permission original read_pointer", 2, "uses"),
            (
                "theme-permission repository:demo:sci-fi read_pointer",
                2,
                "uses",
            ),
            (
                "theme-permission sci-fi read_pointer\ntheme-permission sci-fi read_pointer",
                3,
                "already listed",
            ),
            (
                "wait 1s\ntheme-permission sci-fi read_pointer",
                3,
                "before the first action",
            ),
            (
                "file .config/seeddesk/theme-permissions.json <<END\nEND",
                2,
                "cannot write theme decisions",
            ),
            (
                "file ./.config/./seeddesk/./theme-permissions.json <<END\nEND",
                2,
                "cannot write theme decisions",
            ),
        ],
    );
}

#[test]
fn built_in_effects_follow_the_recorded_theme_through_the_broker() {
    seeddesk_test_seal::seal_test!();
    use crate::compositor::ThemeRepositoryListing;
    use seeddesk_core::renderer_protocol::{ThemeBundlePermissions, ThemeBundleTrustMode};

    let text = "display 640x480@30\n\
                theme sci-fi\n\
                mark first\n\
                wait 100ms\n\
                theme kintsugi\n\
                mark gold\n\
                wait 100ms\n\
                theme vitrail\n\
                mark glass\n\
                wait 100ms\n\
                theme original\n\
                mark last\n\
                wait 100ms\n";
    let script = script::parse(text).unwrap();
    let read = player::at_marks(&script, text, |session| {
        let runtime = &session.runtime;
        let active = runtime
            .wayland
            .desktop_appearance
            .gpu_scene
            .theme_hint
            .as_ref()
            .unwrap();
        let permissions = match runtime.active_theme_listing(false) {
            ThemeRepositoryListing::NotAsset => None,
            ThemeRepositoryListing::BuiltInEffects(ThemeBundleTrustMode::BuiltInGranted {
                permissions,
                ..
            }) => Some(permissions),
            other => panic!("unexpected theme listing {other:?}"),
        };
        let access = runtime.active_desktop_theme_access();
        if permissions.is_some_and(|granted| granted.read_pointer) {
            let access = access.unwrap();
            assert_eq!(access.reference, active.reference);
            // Each bends windows in its own module, following the hand.
            assert_eq!(
                access.operations,
                [
                    crate::desktop_protocol::DesktopThemeOperation::DeformWindows,
                    crate::desktop_protocol::DesktopThemeOperation::ReadPointer
                ]
            );
        } else {
            assert!(access.is_none());
        }
        Ok((active.reference.clone(), permissions))
    })
    .unwrap();
    let module_overlay = ThemeBundlePermissions {
        run_module: true,
        read_pointer: true,
        draw_overlay: true,
        deform_windows: true,
        ..Default::default()
    };
    assert_eq!(
        read,
        [
            ("first".into(), ("sci-fi".into(), Some(module_overlay))),
            ("gold".into(), ("kintsugi".into(), Some(module_overlay))),
            ("glass".into(), ("vitrail".into(), Some(module_overlay))),
            ("last".into(), ("original".into(), None)),
        ]
    );
}

#[test]
fn worker_art_is_present_at_frame_zero_and_each_appearance_change() {
    seeddesk_test_seal::seal_test!();
    // Kohaku's koi is a picture the desktop's background worker prepares;
    // Spectrum and Lodestone draw their backgrounds with their own modules,
    // so the desktop prepares no art for them and drops the art before.
    let text = "display 960x540@60\n\
                theme kohaku\n\
                lead-in 0s\n\
                mark koi\n\
                wait 100ms\n\
                theme spectrum\n\
                mark prism\n\
                wait 100ms\n\
                theme kohaku\n\
                mark return\n\
                wait 100ms\n\
                appearance screen_effects false\n\
                mark off\n\
                wait 100ms\n\
                appearance screen_effects true\n\
                mark on\n\
                wait 100ms\n\
                theme lodestone\n\
                mark compasses\n\
                wait 100ms\n\
                theme kohaku\n\
                mark again\n\
                wait 100ms\n";
    let script = script::parse(text).unwrap();
    let read = player::at_marks(&script, text, |session| {
        let images = &session.runtime.wayland.desktop_background_rasters;
        Ok((
            session.clock().elapsed(),
            images
                .iter()
                .map(|r| r.image.id.clone())
                .collect::<Vec<_>>(),
        ))
    })
    .unwrap();
    assert_eq!(read.len(), 7);
    let (_, (start, koi)) = &read[0];
    assert!(!koi.is_empty());
    for (index, (name, (now, images))) in read.iter().enumerate() {
        // Apply follows the frame at the end of each 100 ms wait.
        // At 60 Hz the wait spans six frames and the mark names the
        // very next one, regardless of how long the worker took.
        let frame = index as u64 * 7;
        assert_eq!(
            *now - *start,
            Duration::from_nanos(frame * 1_000_000_000 / 60),
            "{name}"
        );
        match name.as_str() {
            "koi" | "return" | "on" | "again" => assert_eq!(images, koi, "{name}"),
            // Screen effects off asks for the theme's plain ground.
            "prism" | "off" | "compasses" => assert!(images.is_empty(), "{name}"),
            _ => panic!("unexpected mark {name}"),
        }
    }
}

#[test]
fn background_adoption_waits_for_broker_theme_access_convergence_and_status_checks() {
    use crate::desktop_protocol::{DesktopThemeAccess, DesktopThemeOperation};
    use crate::model::Rect;
    use crate::widget_inspection::{
        UiInventory, UiInventorySource, UiInventorySourceStatus, WidgetInteractionState,
        WidgetInventoryNode, WidgetRegion, WidgetValue,
    };
    use std::sync::Arc;

    let saved = seeddesk_ui::appearance::Snapshot {
        revision: 2,
        preferences: seeddesk_ui::appearance::Preferences {
            theme: seeddesk_ui::appearance::theme::ThemeName::new("lodestone").unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    let identity = serde_json::to_string(&saved).unwrap();

    let inactive = WidgetInteractionState {
        interactive: false,
        enabled: true,
        supports_press: false,
        focused: None,
        checked: None,
        selected: None,
        expanded: None,
    };
    let button_state = WidgetInteractionState {
        interactive: true,
        enabled: true,
        supports_press: true,
        focused: None,
        checked: None,
        selected: None,
        expanded: None,
    };

    let inventory_with = |incarnation: &str, labels: &[&str]| {
        let mut nodes = vec![WidgetInventoryNode {
            control_id: Some("appearance-background-1".to_owned()),
            value: Some(WidgetValue::Resource {
                namespace: "appearance.adopted".to_owned(),
                identity: identity.clone(),
                incarnation: incarnation.to_owned(),
                complete: true,
            }),
            parent: None,
            label: "Desktop background".to_owned(),
            role: "background".to_owned(),
            interaction: inactive.clone(),
            sources: Vec::new(),
            region: WidgetRegion::logical(Rect {
                x: 0,
                y: 0,
                width: 960,
                height: 540,
            }),
        }];
        for label in labels {
            nodes.push(WidgetInventoryNode {
                control_id: None,
                value: None,
                parent: None,
                label: (*label).to_owned(),
                role: "button".to_owned(),
                interaction: button_state.clone(),
                sources: Vec::new(),
                region: WidgetRegion::logical(Rect {
                    x: 0,
                    y: 0,
                    width: 28,
                    height: 34,
                }),
            });
        }
        UiInventory {
            schema: 1,
            sequence: 1,
            session_id: "test".to_owned(),
            broker_build_id: "test".to_owned(),
            desktop_build_id: "test".to_owned(),
            ui_revision: "test".to_owned(),
            sources_total: 1,
            sources_complete: true,
            complete: true,
            sources: vec![UiInventorySource {
                authentication: None,
                application_id: "seeddesk-desktop".to_owned(),
                window: None,
                status: UiInventorySourceStatus::Complete,
                build_id: Some("test".to_owned()),
                nodes_total: Some(nodes.len()),
                nodes_complete: true,
                nodes,
            }],
        }
    };

    let access_for = |reference: &str| {
        Arc::new(DesktopThemeAccess {
            reference: reference.to_owned(),
            commit: None,
            preview_owner: None,
            identity: [0; 32],
            operations: vec![DesktopThemeOperation::ReactToWindows],
        })
    };
    let spectrum = access_for("spectrum");
    let lodestone = access_for("lodestone");
    let settled = inventory_with("settled", &["Microphone: No sound server is answering"]);
    let preparing = inventory_with("preparing", &["Microphone: No sound server is answering"]);

    // Theme adopted during UiInventoryRequested while broker still held the
    // previous theme's access: broker updated access during collection, so
    // the desktop has not reconciled with `lodestone` access yet.
    assert!(!player::background_adoption_ready(
        Some(&spectrum),
        Some(&lodestone),
        Some(&lodestone),
        true,
        &settled,
        Some(&saved),
    ));
    // Broker has not yet forwarded the active theme's access.
    assert!(!player::background_adoption_ready(
        Some(&spectrum),
        Some(&spectrum),
        Some(&lodestone),
        true,
        &settled,
        Some(&saved),
    ));
    // Reconcile is still queued in the broker.
    assert!(!player::background_adoption_ready(
        Some(&lodestone),
        Some(&lodestone),
        Some(&lodestone),
        false,
        &settled,
        Some(&saved),
    ));
    // Access converged, but the background worker is still preparing.
    assert!(!player::background_adoption_ready(
        Some(&lodestone),
        Some(&lodestone),
        Some(&lodestone),
        true,
        &preparing,
        Some(&saved),
    ));
    // Converged access, idle queue, and non-preparing background is ready.
    assert!(player::background_adoption_ready(
        Some(&lodestone),
        Some(&lodestone),
        Some(&lodestone),
        true,
        &settled,
        Some(&saved),
    ));

    // Startup status probes must finish before frame 0 renders.
    assert!(player::status_check_settled(&settled));
    for pending in [
        "Network: Checking the network",
        "Sound output: Checking sound",
        "Microphone: Checking the microphone",
        "Microphone: Checking the microphone · Microphone use cannot be fully checked",
        "Microphone: The sound server has not said whether a program is recording",
    ] {
        assert!(
            !player::status_check_settled(&inventory_with("settled", &[pending])),
            "{pending}"
        );
    }
}

#[test]
fn appearance_lines_after_the_first_action_change_the_appearance() {
    let script = script::parse(
        "display 640x480@30\n\
         theme original\n\
         wait 1s\n\
         theme sci-fi\n\
         high-contrast on\n\
         appearance cursor_size 32\n",
    )
    .unwrap();
    assert_eq!(
        script.appearance,
        [("theme".to_owned(), serde_json::json!("original"))]
    );
    assert_eq!(
        action_items(&script)[1..],
        [
            &Action::Appearance(vec![("theme".to_owned(), serde_json::json!("sci-fi"))]),
            &Action::Appearance(vec![("high_contrast".to_owned(), serde_json::json!(true))]),
            &Action::Appearance(vec![("cursor_size".to_owned(), serde_json::json!(32))]),
        ]
    );
}

/// Tests appearance lines on settings omitted from saved preferences when at default (e.g. screen
/// effects, sounds), and rejects unknown settings by name.
#[test]
fn an_appearance_line_switches_a_setting_away_from_its_default_and_back() {
    let defaults = seeddesk_ui::appearance::Snapshot::default().preferences;
    assert!(defaults.screen_effects);
    let off = player::preferences_with(
        &defaults,
        &[("screen_effects".to_owned(), serde_json::json!(false))],
    )
    .unwrap();
    assert!(!off.screen_effects);
    let on = player::preferences_with(
        &off,
        &[("screen_effects".to_owned(), serde_json::json!(true))],
    )
    .unwrap();
    assert_eq!(on, defaults);
    let sounds = player::preferences_with(
        &defaults,
        &[
            ("ambient_sounds".to_owned(), serde_json::json!(true)),
            ("typing_sounds".to_owned(), serde_json::json!(true)),
        ],
    )
    .unwrap();
    assert!(sounds.ambient_sounds && sounds.typing_sounds);

    let script = script::parse(
        "display 640x480@30\n\
         appearance screen_effects false\n\
         wait 1s\n\
         appearance screen_effects true\n",
    )
    .unwrap();
    assert_eq!(
        script.appearance,
        [("screen_effects".to_owned(), serde_json::json!(false))]
    );
    let refused = player::preferences_with(
        &defaults,
        &[("screen_efects".to_owned(), serde_json::json!(false))],
    )
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("screen_efects"),
        "{refused:#}"
    );
}

#[test]
fn the_wheel_turns_notches_down_or_up() {
    let script =
        script::parse("display 320x240@30\nscroll down 3\nscroll up 10 over 2s\n").unwrap();
    assert_eq!(
        action_items(&script),
        [
            &Action::Scroll {
                notches: 3,
                over: Duration::from_millis(180)
            },
            &Action::Scroll {
                notches: -10,
                over: Duration::from_secs(2)
            },
        ]
    );
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("scroll sideways 3\n", 2, "scroll up|down"),
            ("scroll down 0\n", 2, "from 1 to 200"),
            ("scroll down 3 slowly\n", 2, "scroll up|down"),
        ],
    );
}

#[test]
fn the_pointer_is_shown_unless_the_scene_hides_it() {
    let shown = script::parse("display 320x240@30\nwait 1s\n").unwrap();
    assert!(!shown.pointer_hidden);
    let hidden = script::parse("display 320x240@30\npointer hidden\nwait 1s\n").unwrap();
    assert!(hidden.pointer_hidden);
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("pointer gone\n", 2, "`hidden` or `shown`"),
            ("wait 1s\npointer hidden\n", 3, "before the first action"),
        ],
    );
}

#[test]
fn theme_artwork_is_left_out_unless_the_scene_asks_for_all_of_it() {
    let ordinary = script::parse("display 320x240@30\nwait 1s\n").unwrap();
    assert!(!ordinary.theme_artwork);
    let full = script::parse("display 320x240@30\ntheme-artwork full\nwait 1s\n").unwrap();
    assert!(full.theme_artwork && full.exact());
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("theme-artwork some\n", 2, "theme artwork is `full`"),
            (
                "wait 1s\ntheme-artwork full\n",
                3,
                "before the first action",
            ),
        ],
    );
}

/// The theme's whole background is in every frame from the first a theme is
/// shown in, the same in each recording; frames of a theme that brings none,
/// and everything in front, are those of a recording without it.
#[test]
fn full_theme_artwork_follows_the_theme_frame_by_frame_and_repeats_exactly() {
    seeddesk_test_seal::seal_test!();
    const SIZE: [usize; 2] = [800, 600];
    let text = |artwork: &str| {
        format!(
            "display 800x600@30\n{artwork}pointer hidden\nlead-in 100ms\n\
             mark original\nwait 100ms\n\
             theme sci-fi\nmark scifi\nwait 300ms\n\
             theme vitrail\nmark vitrail\nwait 200ms\n\
             theme original\nmark returned\nwait 100ms\n"
        )
    };
    let directory = tempfile::tempdir().unwrap();
    let record = |take: &str, artwork: &str| {
        record_in_a_process_of_its_own(directory.path(), take, Some(&text(artwork)))
    };
    let plain = record("plain", "");
    let full = record("full", "theme-artwork full\n");
    let again = record("again", "theme-artwork full\n");
    assert_eq!(full["frames"], again["frames"], "two recordings differ");
    assert_eq!(full["sidecar"], again["sidecar"]);
    assert_eq!(full["sidecar"]["theme_artwork"], "full");
    assert!(plain["sidecar"].get("theme_artwork").is_none());
    assert_eq!(
        plain["frames"].as_array().unwrap().len(),
        full["frames"].as_array().unwrap().len()
    );

    // The emblem: 64 pixels at this size, 40 from both edges.
    let emblem = |pixels: &[u8]| {
        (SIZE[1] - 104..SIZE[1] - 40)
            .flat_map(|y| {
                let row = (y * SIZE[0] + SIZE[0] - 104) * 4;
                pixels[row..row + 64 * 4].to_vec()
            })
            .collect::<Vec<_>>()
    };
    let picture = |take: &str, name: &str| {
        std::fs::read(directory.path().join(format!("{take}-{name}.rgba"))).unwrap()
    };
    for name in ["original", "returned"] {
        let frame = mark_frame(&full["sidecar"], name);
        assert_eq!(full["frames"][frame], plain["frames"][frame], "{name}");
    }
    for name in ["scifi", "vitrail"] {
        let changed = emblem(&picture("plain", name))
            .chunks(4)
            .zip(emblem(&picture("full", name)).chunks(4))
            .filter(|(plain, full)| (0..3).any(|c| plain[c].abs_diff(full[c]) > 8))
            .count();
        assert!(changed > 400, "{name} shows no emblem: {changed} pixels");
    }
}

#[test]
fn checkout_names_a_place_in_the_home_folder_once() {
    let none = script::parse("display 320x240@30\nwait 1s\n").unwrap();
    assert_eq!(none.checkout, None);
    let copied = script::parse("display 320x240@30\ncheckout SeedDesk\nwait 1s\n").unwrap();
    assert_eq!(copied.checkout.as_deref(), Some("SeedDesk"));
    let nested = script::parse("display 320x240@30\ncheckout \"Projects/See Desk\"\n").unwrap();
    assert_eq!(nested.checkout.as_deref(), Some("Projects/See Desk"));
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("checkout", 2, "`checkout PATH`"),
            ("checkout /mnt/sds", 2, "not a plain path"),
            ("checkout ../x", 2, "not a plain path"),
            ("checkout a\ncheckout b", 3, "copied once"),
            ("wait 1s\ncheckout a", 3, "before the first action"),
        ],
    );
}

/// Tests SeedTerm's sealed shell directives: output lines appear one cadence apart, \wait pauses,
/// and the prompt follows one cadence after the last line.
#[test]
fn shell_lines_give_seedterms_shell_its_folder_and_its_commands() {
    let text = "display 320x240@30\napp seedterm\ncheckout SeedDesk\nshell in SeedDesk\n\
                shell \"make build\" <<END cadence 200ms\n\
                Dependency supply-chain precheck passed: 303 exact crates.io versions\n\
                \\wait 2s\n\
                \u{1b}[1;32m    Finished\u{1b}[0m `release` profile # not a comment\n\
                END\n\
                shell \"  sudo make run-fast \" <<OUT\nOUT\n\
                open \"SeedTerm\"\n";
    let parsed = script::parse(text).unwrap();
    assert_eq!(parsed.shell.directory.as_deref(), Some("SeedDesk"));
    let [build, run] = parsed.shell.commands.as_slice() else {
        panic!("two commands: {:?}", parsed.shell.commands);
    };
    assert_eq!(build.command, "make build");
    assert_eq!(build.line, 5);
    assert_eq!(
        build
            .output
            .iter()
            .map(|line| (line.at_ms, line.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                200,
                "Dependency supply-chain precheck passed: 303 exact crates.io versions"
            ),
            (
                2400,
                "\u{1b}[1;32m    Finished\u{1b}[0m `release` profile # not a comment"
            ),
        ]
    );
    assert_eq!(build.prompt_ms, 2600);
    assert_eq!(run.command, "sudo make run-fast");
    assert!(run.output.is_empty());
    assert_eq!(run.prompt_ms, 300, "the default cadence");
    assert_eq!(parsed.actions.len(), 1);

    // The recorder hands SeedTerm what it needs to play them, and where a
    // command the script does not name fails the recording.
    let directory = tempfile::tempdir().unwrap();
    let failure = directory.path().join("footage-failure.txt");
    let seedterm = App {
        id: "seedterm".into(),
        repository: None,
    };
    let program = player::footage_program(
        &seedterm,
        &parsed,
        &failure,
        &player::RepositoryApps::default(),
        &[],
    )
    .unwrap();
    let file = directory.path().join(player::SHELL_FILE);
    assert_eq!(
        program.environment_value("SEEDDESK_FOOTAGE_SHELL"),
        Some(&file.clone().into_os_string())
    );
    assert_eq!(
        program.environment_value("SEEDDESK_FOOTAGE_FAILURE"),
        Some(&failure.into_os_string())
    );
    let described: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(described["account"], "seeddesk");
    assert_eq!(described["host"], player::HOST);
    assert_eq!(
        described["home"],
        directory.path().join("home").to_str().unwrap()
    );
    assert_eq!(described["directory"], "SeedDesk");
    assert_eq!(described["commands"][0]["command"], "make build");
    assert_eq!(described["commands"][0]["output"][1]["at_ms"], 2400);
    assert_eq!(described["commands"][1]["prompt_ms"], 300);

    for (text, line, fragment) in [
        (
            "display 320x240@30\nshell \"ls\" <<END\nEND\n",
            2,
            "declare `app seedterm`",
        ),
        (
            "display 320x240@30\napp seedterm\nshell \"ls\"\n",
            3,
            "`shell in PATH`",
        ),
        (
            "display 320x240@30\napp seedterm\nshell \"ls\" <<END\nfile.txt\n",
            3,
            "never reaches `END`",
        ),
        (
            "display 320x240@30\napp seedterm\nshell \"ls\" <<END\nEND\nshell ls <<END\nEND\n",
            5,
            "given once",
        ),
        (
            "display 320x240@30\napp seedterm\nshell \"cd SeedDesk\" <<END\nEND\n",
            3,
            "the shell's own",
        ),
        (
            "display 320x240@30\napp seedterm\nshell \"ls\" <<END pace 1s\nEND\n",
            3,
            "takes `cadence`",
        ),
        (
            "display 320x240@30\napp seedterm\nshell \"ls\" <<END\n\\wait soon\nEND\n",
            3,
            "soon",
        ),
        (
            "display 320x240@30\napp seedterm\nshell in /etc\n",
            3,
            "not a plain path",
        ),
        (
            "display 320x240@30\napp seedterm\nshell in a\nshell in b\n",
            4,
            "one folder",
        ),
        (
            "display 320x240@30\napp seedterm\nwait 1s\nshell \"ls\" <<END\nEND\n",
            4,
            "before the first action",
        ),
    ] {
        let error = script::parse(text).unwrap_err();
        assert_eq!(error.line, line, "{text}: {}", error.message);
        assert!(
            error.message.contains(fragment),
            "{text}: {}",
            error.message
        );
    }
}

/// Checkout copy excludes build/test/recording artifacts and symlinks, stamping every entry with
/// the session time rather than host copy time.
#[test]
fn the_checkouts_copy_holds_its_sources_and_carries_the_sessions_time() {
    use std::os::unix::fs::symlink;
    let scratch = tempfile::tempdir().unwrap();
    let checkout = scratch.path().join("worktree");
    let write = |path: &str, contents: &str| {
        let path = checkout.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, contents).unwrap();
    };
    write("TestJobDefinitions.json", "{}\n");
    write("apps/calculator/src/tjm.json", "{\"eval.rs\": {}}\n");
    write("apps/calculator/src/eval.rs", "fn eval() {}\n");
    write(".git/HEAD", "ref: refs/heads/main\n");
    write("target/release/seeddesk", "built");
    write("apps/calculator/target/debug/calculator", "built");
    write("scripts/__pycache__/footage.cpython.pyc", "compiled");
    write(".artifacts/footage/take-1/footage.json", "{}");
    write("app-repositories/README", "a link to a repository");
    write("tests/vm/cache/guest.qcow2", "an image");
    write("tests/vm/cases.py", "cases = []\n");
    symlink("/etc/hostname", checkout.join("linked")).unwrap();
    let home = scratch.path().join("home");
    player::copy_checkout(&checkout, &home.join("SeedDesk")).unwrap();
    let mut copied = Vec::new();
    let mut pending = vec![home.join("SeedDesk")];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                copied.push(
                    path.strip_prefix(home.join("SeedDesk"))
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned(),
                );
            }
        }
    }
    copied.sort();
    assert_eq!(
        copied,
        [
            "TestJobDefinitions.json",
            "apps/calculator/src/eval.rs",
            "apps/calculator/src/tjm.json",
            "tests/vm/cases.py",
        ]
    );
    assert_eq!(
        std::fs::read_to_string(home.join("SeedDesk/apps/calculator/src/tjm.json")).unwrap(),
        "{\"eval.rs\": {}}\n"
    );
    let session = std::time::UNIX_EPOCH + Duration::from_secs(1_767_268_801);
    player::stamp_home(&home, session).unwrap();
    for path in [
        "SeedDesk",
        "SeedDesk/TestJobDefinitions.json",
        "SeedDesk/apps/calculator",
        "SeedDesk/apps/calculator/src/eval.rs",
    ] {
        assert_eq!(
            std::fs::metadata(home.join(path))
                .unwrap()
                .modified()
                .unwrap(),
            session,
            "{path}"
        );
    }
}

/// Every recorded app runs in UTC so file timestamps (e.g. in File Explorer) match the bar's UTC
/// clock regardless of the host timezone.
#[test]
fn every_app_the_recorder_starts_reads_times_in_the_bars_zone() {
    let script = script::parse("display 320x240@30\napp file-explorer notepad\nwait 1s\n").unwrap();
    for app in &script.apps {
        let program = player::footage_program(
            app,
            &script,
            std::path::Path::new("/tmp/footage-failure.txt"),
            &player::RepositoryApps::default(),
            &[],
        )
        .unwrap();
        assert_eq!(
            program.environment_value("TZ").map(|zone| zone.as_os_str()),
            Some(std::ffi::OsStr::new(player::APP_TIME_ZONE)),
            "{}",
            app.id
        );
    }
    assert_eq!(player::APP_TIME_ZONE, "UTC0");
}

/// Tests clock (UTC, once before first action) and time-limit (overrides the pool's 1h default in
/// whole minutes/hours up to 1d), plus line-numbered errors.
#[test]
fn a_time_limit_line_gives_a_recording_hours_and_refuses_what_is_no_limit() {
    script::parse("display 320x240@30\ntime-limit 3h\nwait 1s\n").unwrap();
    assert_eq!(
        script::time_limit("3h"),
        Ok(Duration::from_secs(3 * 60 * 60))
    );
    assert_eq!(
        script::time_limit("90min"),
        Ok(Duration::from_secs(90 * 60))
    );
    assert_eq!(script::time_limit("24h"), Ok(script::LONGEST_TIME_LIMIT));
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("time-limit 25h", 2, "at most 24h"),
            ("time-limit 0h", 2, "write 3h or 90min"),
            ("time-limit 1.5h", 2, "write 3h or 90min"),
            ("time-limit 90s", 2, "write 3h or 90min"),
            ("time-limit h", 2, "write 3h or 90min"),
            ("time-limit", 2, "time-limit HOURSh"),
            ("time-limit 2h\ntime-limit 3h", 3, "set once"),
            (
                "wait 1s\ntime-limit 2h",
                3,
                "belongs before the first action",
            ),
        ],
    );
}

#[test]
fn a_clock_line_sets_when_the_session_starts_and_refuses_what_is_no_time() {
    let at = |text: &str| {
        script::parse(&format!("display 320x240@30\n{text}\nwait 1s\n"))
            .unwrap()
            .clock
    };
    assert_eq!(
        at("clock 2026-12-23T18:59:00Z"),
        Some(Duration::from_secs(1_798_052_340))
    );
    assert_eq!(
        at("clock 2026-12-23T18:59Z"),
        Some(Duration::from_secs(1_798_052_340)),
        "the seconds may be left out"
    );
    assert_eq!(
        at("clock 2026-01-01T12:00:00Z"),
        Some(crate::clock::HARNESS_WALL_START)
    );
    assert_eq!(at("clock 1970-01-01T00:00:00Z"), Some(Duration::ZERO));
    assert_eq!(
        at("clock 2028-02-29T23:59:59Z"),
        Some(Duration::from_secs(1_835_481_599)),
        "a leap year has its 29 February"
    );
    for text in [
        "2026-12-23T18:59:00Z",
        "1970-01-01T00:00:00Z",
        "2028-02-29T23:59:59Z",
        "2399-12-31T23:59:59Z",
    ] {
        let start = at(&format!("clock {text}")).unwrap();
        assert_eq!(script::utc_text(start), text, "read back as written");
    }
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("clock 2026-12-23T18:59:00", 2, "ending in Z"),
            ("clock 2026-12-23T19:59:00+01:00", 2, "ending in Z"),
            (
                "clock 2026-12-23 18:59:00Z",
                2,
                "write `clock YYYY-MM-DDTHH:MM:SSZ`",
            ),
            ("clock", 2, "write `clock YYYY-MM-DDTHH:MM:SSZ`"),
            ("clock 23.12.2026T18:59Z", 2, "no date and time"),
            ("clock 2026-12-23T18Z", 2, "no date and time"),
            ("clock 2026-12-23T8:59Z", 2, "no date and time"),
            ("clock 2026-13-01T00:00Z", 2, "months run 01 to 12"),
            ("clock 2026-00-01T00:00Z", 2, "months run 01 to 12"),
            (
                "clock 2026-02-29T00:00Z",
                2,
                "day 29 of a month with 28 days",
            ),
            (
                "clock 2026-04-31T00:00Z",
                2,
                "day 31 of a month with 30 days",
            ),
            (
                "clock 2026-12-00T00:00Z",
                2,
                "day 0 of a month with 31 days",
            ),
            ("clock 2026-12-23T24:00Z", 2, "hours run 00 to 23"),
            ("clock 2026-12-23T18:60Z", 2, "hours run 00 to 23"),
            ("clock 2026-12-23T18:59:60Z", 2, "hours run 00 to 23"),
            ("clock 1969-12-31T23:59:59Z", 2, "a year from 1970 to 2399"),
            ("clock 2400-01-01T00:00Z", 2, "a year from 1970 to 2399"),
            (
                "clock 2026-12-23T18:59Z\nclock 2026-12-24T18:59Z",
                3,
                "set once",
            ),
            (
                "wait 1s\nclock 2026-12-23T18:59Z",
                3,
                "before the first action",
            ),
        ],
    );
}

/// Without a `clock` line nothing moves: the session starts at the harness's
/// own `2026-01-01 12:00 UTC`, and the Mutator's repository's commits carry
/// that time as they always have.
#[test]
fn without_a_clock_line_the_session_starts_at_the_harness_noon() {
    let script = script::parse("display 320x240@30\nwait 1s\n").unwrap();
    assert_eq!(script.clock, None);
    assert_eq!(player::git_date(&script), "2026-01-01T12:00:00Z");
    assert_eq!(
        script::utc_text(crate::clock::HARNESS_WALL_START),
        "2026-01-01T12:00:00Z"
    );
    let set = script::parse("display 320x240@30\nclock 2026-12-23T18:59:00Z\nwait 1s\n").unwrap();
    assert_eq!(player::git_date(&set), "2026-12-23T18:59:00Z");
}

/// Verifies clock advances the bar, calendar initial month, and home folder mtimes from the
/// configured start; the lock screen reads from the same clock source as the bar.
#[test]
fn a_recording_shows_the_date_and_time_its_clock_line_starts_at() {
    seeddesk_test_seal::seal_test!();
    let text = "display 640x480@24\n\
                clock 2026-12-23T18:59:00Z\n\
                file notes.txt <<END\nThe teaser.\nEND\n\
                mark start\n\
                wait 60s\n\
                mark minute\n\
                click control button \"Clock\"\n\
                wait 500ms\n\
                mark calendar\n";
    let script = script::parse(text).unwrap();
    let read = player::at_marks(&script, text, |session| {
        let notes = std::fs::metadata(session.directory().join("home/notes.txt"))?.modified()?;
        Ok((session.generation_state(), notes))
    })
    .unwrap();
    let clock = |name: &str| {
        let (_, (state, _)) = read.iter().find(|(mark, _)| mark == name).unwrap();
        let clock = &state["clock"];
        let field = |field: &str| clock[field].as_i64().unwrap();
        (
            field("year"),
            field("month"),
            field("day"),
            field("hour"),
            field("minute"),
            field("second"),
        )
    };
    // The lead-in is 24 frames of a 24 Hz display, each a whole number of
    // nanoseconds a little short of 1/24 s: the first kept frame comes just
    // before the bar's next second, as it does at the harness's noon.
    assert_eq!(clock("start"), (2026, 12, 23, 18, 59, 0));
    assert_eq!(clock("minute"), (2026, 12, 23, 19, 0, 0));
    let (_, (state, notes)) = read.iter().find(|(mark, _)| mark == "calendar").unwrap();
    assert_eq!(
        (&state["calendar"]["year"], &state["calendar"]["month"]),
        (&serde_json::json!(2026), &serde_json::json!(12)),
        "{}",
        state["calendar"]
    );
    // Stamped at the first kept frame: the clock's start and the lead-in.
    let stamped = notes.duration_since(std::time::UNIX_EPOCH).unwrap();
    assert!(
        stamped > Duration::from_secs(1_798_052_340)
            && stamped <= Duration::from_secs(1_798_052_341),
        "{stamped:?}"
    );
}

/// `maintainer-mode` turns Maintainer Mode on in the Mutator before it
/// opens; it sets the scene up, takes nothing and needs `app mutator`.
#[test]
fn maintainer_mode_is_off_unless_the_scene_turns_it_on() {
    let off = script::parse("display 320x240@30\napp mutator\nwait 1s\n").unwrap();
    assert_eq!(off.maintainer_mode, None);
    let on = script::parse("display 320x240@30\napp mutator\nmaintainer-mode\nwait 1s\n").unwrap();
    assert_eq!(on.maintainer_mode, Some(3));
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("app mutator\nmaintainer-mode on\n", 3, "takes nothing"),
            (
                "app mutator\nwait 1s\nmaintainer-mode\n",
                4,
                "before the first action",
            ),
            (
                "app calculator\nmaintainer-mode\n",
                3,
                "declare `app mutator`",
            ),
        ],
    );
}

/// Tests manager scene-setup directives (requires app mutator) in legal chronological order:
/// landed/conflicted, integrated and gating, then queued.
#[test]
fn manager_lines_tell_the_merge_managers_history_in_an_order_it_can_have() {
    let script = script::parse(
        "display 320x240@30\napp mutator\n\
         manager landed \"World clock in the bar\"\n\
         manager conflict \"Dark mode for Paint\"\n\
         manager integrated \"Faster file search\"\n\
         manager gate\n\
         manager queued \"Bigger icons\"\n\
         wait 1s\n",
    )
    .unwrap();
    let told = script
        .manager
        .iter()
        .map(|done| (done.did.as_str(), done.chat.as_deref(), done.line))
        .collect::<Vec<_>>();
    assert_eq!(
        told,
        [
            ("landed", Some("World clock in the bar"), 3),
            ("conflict", Some("Dark mode for Paint"), 4),
            ("integrated", Some("Faster file search"), 5),
            ("gate", None, 6),
            ("queued", Some("Bigger icons"), 7),
        ]
    );
    let none = script::parse("display 320x240@30\napp mutator\nwait 1s\n").unwrap();
    assert!(none.manager.is_empty());
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("app mutator\nmanager merged \"A\"\n", 3, "write `manager"),
            ("app mutator\nmanager landed\n", 3, "write `manager"),
            ("app mutator\nmanager gate \"A\"\n", 3, "write `manager"),
            (
                "app mutator\nwait 1s\nmanager landed \"A\"\n",
                4,
                "before the first action",
            ),
            (
                "app calculator\nmanager landed \"A\"\n",
                3,
                "declare `app mutator`",
            ),
            (
                "app mutator\nmanager landed \"A\"\nmanager conflict \"A\"\n",
                4,
                "already holds \"A\"'s work",
            ),
            ("app mutator\nmanager gate\n", 3, "`manager integrated"),
            (
                "app mutator\nmanager integrated \"A\"\nmanager gate\nmanager gate\n",
                5,
                "one gate at a time",
            ),
            (
                "app mutator\nmanager integrated \"A\"\n",
                3,
                "end its history with `manager gate`",
            ),
            (
                "app mutator\nmanager queued \"A\"\n",
                3,
                "follows `manager gate`",
            ),
            (
                "app mutator\nmanager integrated \"A\"\nmanager landed \"B\"\n",
                4,
                "comes before every `manager integrated`",
            ),
            (
                "app mutator\nmanager integrated \"A\"\nmanager gate\nmanager conflict \"B\"\n",
                5,
                "comes before `manager gate`",
            ),
        ],
    );
}

/// manager approve-dependency must end the manager's history (once per release); multiple lines
/// combine into a single dependency-approval question.
#[test]
fn approve_dependency_lines_hold_a_landing_for_the_person() {
    const SHA: &str = "48e13bd8c0e9365c43cfa5c9e8f9ad49d3c8444926c9aac819e0e4dc503c8fdf";
    let script = script::parse(&format!(
        "display 320x240@30\napp mutator\n\
         manager landed \"World clock in the bar\"\n\
         manager approve-dependency \"Secure downloads\" rustls 0.23.46 young sha {SHA} \
         eligible 2026-11-13 reason \"Fixes RUSTSEC-2026-0346.\"\n\
         manager approve-dependency \"Secure downloads\" tiny-crate 0.1.0 unestablished \
         sha {SHA} criteria safe-to-run reason \"Reviewed.\"\n\
         wait 1s\n"
    ))
    .unwrap();
    let told = script
        .manager
        .iter()
        .map(|done| (done.did.as_str(), done.chat.as_deref(), done.line))
        .collect::<Vec<_>>();
    assert_eq!(
        told,
        [
            ("landed", Some("World clock in the bar"), 3),
            ("approve-dependency", Some("Secure downloads"), 4),
            ("approve-dependency", Some("Secure downloads"), 5),
        ]
    );
    assert_eq!(
        serde_json::to_value(&script.manager[1]).unwrap(),
        serde_json::json!({
            "did": "approve-dependency",
            "chat": "Secure downloads",
            "release": {
                "kind": "young_release",
                "name": "rustls",
                "version": "0.23.46",
                "sha256": SHA,
                "reason": "Fixes RUSTSEC-2026-0346.",
                "eligible_date": "2026-11-13",
            },
            "line": 4,
        })
    );
    assert_eq!(
        script.manager[2]
            .release
            .as_ref()
            .unwrap()
            .criteria
            .as_deref(),
        Some("safe-to-run")
    );
    let held = format!("manager approve-dependency \"A\" rustls 0.23.46 sha {SHA} reason \"R\"");
    for (text, line, fragment) in [
        (
            format!("app mutator\n{held}\nmanager landed \"B\"\n"),
            4,
            "takes nothing else in",
        ),
        (
            format!("app mutator\nmanager integrated \"B\"\nmanager gate\n{held}\n"),
            5,
            "only once its gate passed",
        ),
        (
            format!("app mutator\nmanager landed \"A\"\n{held}\n"),
            4,
            "already holds \"A\"'s work",
        ),
        (
            format!("app mutator\n{held}\n{held}\n"),
            4,
            "already asks about rustls 0.23.46",
        ),
        (
            "app mutator\nmanager approve-dependency \"A\" rustls 0.23.46 reason \"R\"\n".into(),
            3,
            "add `sha SHA`",
        ),
        (
            "app mutator\nmanager approve-dependency \"A\" rustls 0.23.46 sha 48e1 reason \"R\"\n"
                .into(),
            3,
            "no SHA-256 digest",
        ),
        (
            format!("app mutator\nmanager approve-dependency \"A\" rustls 0.23.46 sha {SHA}\n"),
            3,
            "add `reason",
        ),
        (
            format!(
                "app mutator\nmanager approve-dependency \"A\" c 0.1.0 unestablished sha {SHA} \
                 reason \"R\"\n"
            ),
            3,
            "add `criteria safe-to-run`",
        ),
        (
            format!("app mutator\n{held} eligible 13.11.2026\n"),
            3,
            "write YYYY-MM-DD",
        ),
        (
            format!("app mutator\n{held} criteria safe-to-run\n"),
            3,
            "only an unestablished crate",
        ),
        (
            format!("app calculator\n{held}\n"),
            3,
            "declare `app mutator`",
        ),
    ] {
        let error = script::parse(&format!("display 320x240@30\n{text}")).unwrap_err();
        assert_eq!(error.line, line, "{text}");
        assert!(
            error.message.contains(fragment),
            "{text}: {}",
            error.message
        );
    }
}

/// Tests pool scene-setup directives (requires app mutator): servers, running/waiting/finished
/// jobs, priority/side queues; every referenced owner, server, and job must be declared.
#[test]
fn pool_lines_tell_what_the_test_worker_pool_holds() {
    let script = script::parse(
        "display 320x240@30\napp mutator\n\
         chat \"World clock\" model claude-opus55 <<END\nEND\n\
         chat \"Dark mode\" model claude-opus55 <<END\nEND\n\
         pool server \"builder\"\n\
         pool priority \"World clock\"\n\
         pool side-queue \"Dark mode\"\n\
         pool run \"World clock\" build-rust-mutator on \"builder\" for 90s\n\
         pool wait \"World clock\" tests-root-footage-mutator after build-rust-mutator\n\
         pool run merge-manager fmt-seeddesk-mutator\n\
         pool wait \"Dark mode\" clippy-seeddesk-mutator\n\
         pool done tests-root-footage passed took 2.5s on \"builder\"\n\
         pool done tests-root-footage failed\n\
         wait 1s\n",
    )
    .unwrap();
    #[derive(Debug, Default, PartialEq, Eq)]
    struct ExpectedPool<'a> {
        what: &'a str,
        owner: Option<&'a str>,
        job: Option<&'a str>,
        server: Option<&'a str>,
        after: Option<&'a str>,
        passed: Option<bool>,
        millis: Option<u64>,
        line: usize,
    }
    let told: Vec<ExpectedPool<'_>> = script
        .pool
        .iter()
        .map(|pooled| ExpectedPool {
            what: pooled.what.as_str(),
            owner: pooled.owner.as_deref(),
            job: pooled.job.as_deref(),
            server: pooled.server.as_deref(),
            after: pooled.after.as_deref(),
            passed: pooled.passed,
            millis: pooled.millis,
            line: pooled.line,
        })
        .collect();
    assert_eq!(
        told,
        [
            ExpectedPool {
                what: "server",
                server: Some("builder"),
                line: 7,
                ..Default::default()
            },
            ExpectedPool {
                what: "priority",
                owner: Some("World clock"),
                line: 8,
                ..Default::default()
            },
            ExpectedPool {
                what: "side-queue",
                owner: Some("Dark mode"),
                line: 9,
                ..Default::default()
            },
            ExpectedPool {
                what: "run",
                owner: Some("World clock"),
                job: Some("build-rust-mutator"),
                server: Some("builder"),
                millis: Some(90_000),
                line: 10,
                ..Default::default()
            },
            ExpectedPool {
                what: "wait",
                owner: Some("World clock"),
                job: Some("tests-root-footage-mutator"),
                after: Some("build-rust-mutator"),
                line: 11,
                ..Default::default()
            },
            ExpectedPool {
                what: "run",
                owner: Some("merge-manager"),
                job: Some("fmt-seeddesk-mutator"),
                line: 12,
                ..Default::default()
            },
            ExpectedPool {
                what: "wait",
                owner: Some("Dark mode"),
                job: Some("clippy-seeddesk-mutator"),
                line: 13,
                ..Default::default()
            },
            ExpectedPool {
                what: "done",
                job: Some("tests-root-footage"),
                server: Some("builder"),
                passed: Some(true),
                millis: Some(2_500),
                line: 14,
                ..Default::default()
            },
            ExpectedPool {
                what: "done",
                job: Some("tests-root-footage"),
                passed: Some(false),
                line: 15,
                ..Default::default()
            },
        ]
    );
    let none = script::parse("display 320x240@30\napp mutator\nwait 1s\n").unwrap();
    assert!(none.pool.is_empty());
    assert_parse_errors_at(
        "display 320x240@30\napp mutator\nchat \"A\" model claude-opus55 <<END\nEND\n",
        &[
            ("pool\n", 5, "write `pool server"),
            ("pool sleep \"A\"\n", 5, "write `pool server"),
            ("pool run \"A\"\n", 5, "write `pool server"),
            (
                "pool run \"A\" fmt-x after fmt-y\n",
                5,
                "write `pool server",
            ),
            ("pool run \"A\" fmt-x for 1s for 2s\n", 5, "said once"),
            ("pool run \"A\" fmt-x for 0s\n", 5, "no time a job runs for"),
            (
                "pool wait \"A\" fmt-x after fmt-x\n",
                5,
                "cannot wait for itself",
            ),
            (
                "pool run \"A\" fmt-x\npool wait \"A\" fmt-x\n",
                6,
                "already has fmt-x in the pool",
            ),
            ("pool done fmt-x flaky\n", 5, "`passed` or `failed`"),
            ("pool server \"local\"\n", 5, "no server alias"),
            ("pool server \"a b\"\n", 5, "no server alias"),
            ("pool server \"b\"\npool server \"b\"\n", 6, "added once"),
            ("pool priority merge-manager\n", 5, "marks a chat"),
            (
                "pool priority \"A\"\npool priority \"A\"\n",
                6,
                "marked so once",
            ),
            ("wait 1s\npool server \"b\"\n", 6, "before the first action"),
            ("pool run \"B\" fmt-x\n", 5, "no `chat` sets up \"B\""),
            ("pool side-queue \"B\"\n", 5, "no `chat` sets up \"B\""),
            (
                "pool run \"A\" fmt-x on \"builder\"\n",
                5,
                "no `pool server \"builder\"`",
            ),
            (
                "pool done fmt-x passed on \"builder\"\n",
                5,
                "no `pool server \"builder\"`",
            ),
            (
                "pool run merge-manager fmt-y\npool wait \"A\" fmt-x after fmt-y\n",
                6,
                "none of \"A\"'s jobs",
            ),
        ],
    );
    assert_parse_error(
        "display 320x240@30\napp calculator\npool server \"b\"\n",
        Some(3),
        "declare `app mutator`",
    );
    // A job may wait for one of its owner's set up on a later line.
    script::parse(
        "display 320x240@30\napp mutator\n\
         pool wait merge-manager tests-x after build-x\n\
         pool run merge-manager build-x\n",
    )
    .unwrap();
}

/// `finish-review` ends a review the hand starts, naming its code review or
/// its security lens by the name `review-pr` gives it; a chat no `review-pr`
/// names is refused.
#[test]
fn finish_review_names_a_chat_of_a_review_the_hand_starts() {
    let opening = "display 320x240@30\n\
                   app mutator\n\
                   maintainer-mode\n\
                   chat \"Opus\" model claude-opus55 <<END\n\
                   END\n\
                   review-pr \"Review\" lens \"Lens\"\n";
    let script = script::parse(&format!(
        "{opening}finish-review \"Review\"\nfinish-review \"Lens\"\n"
    ))
    .unwrap();
    assert_eq!(
        script
            .actions
            .iter()
            .map(|action| (&action.item, action.line))
            .collect::<Vec<_>>(),
        [
            (
                &Action::FinishReview {
                    chat: "Review".into()
                },
                7
            ),
            (
                &Action::FinishReview {
                    chat: "Lens".into()
                },
                8
            ),
        ]
    );
    assert_parse_errors_at(
        opening,
        &[
            (
                "finish-review \"Opus\"\n",
                7,
                "no `review-pr` names \"Opus\"",
            ),
            (
                "finish-review \"Nobody\"\n",
                7,
                "no `chat`, `new-chat` or `review-pr` sets up \"Nobody\"",
            ),
            (
                "finish-review \"Review\" now\n",
                7,
                "write `finish-review \"CHAT\"`",
            ),
        ],
    );
    assert_parse_error(
        "display 320x240@30\napp calculator\nfinish-review \"Review\"\n",
        Some(3),
        "`app mutator`",
    );
}

/// Tests review-pr scene setup (creates chats referenced by ask, reply, and progress); requires
/// Maintainer Mode for the button and a chat whose provider the dialog offers.
#[test]
fn review_pr_names_the_chats_the_hands_review_creates() {
    let script = script::parse(
        "display 320x240@30\n\
         app mutator\n\
         maintainer-mode\n\
         chat \"Opus\" model claude-opus55 <<END\n\
         END\n\
         review-pr \"Review\" lens \"Lens\"\n\
         review-pr \"Second review\"\n\
         reply \"Lens\" \"AGENTS.md steers agents.\"\n",
    )
    .unwrap();
    assert_eq!(
        script
            .reviews
            .iter()
            .map(|review| (review.code.as_str(), review.lens.as_deref(), review.line))
            .collect::<Vec<_>>(),
        [("Review", Some("Lens"), 6), ("Second review", None, 7)]
    );
    assert_parse_errors_at(
        "display 320x240@30\napp mutator\nmaintainer-mode\nchat \"Opus\" <<END\nEND\n",
        &[
            ("review-pr \"Opus\"\n", 6, "already called \"Opus\""),
            ("review-pr \"Same\" lens \"Same\"\n", 6, "two names"),
            (
                "review-pr \"Review\" security \"Lens\"\n",
                6,
                "write `review-pr",
            ),
            (
                "wait 1s\nreview-pr \"Review\"\n",
                7,
                "before the first action",
            ),
        ],
    );
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            (
                "app mutator\nchat \"Opus\" <<END\nEND\nreview-pr \"Review\"\n",
                5,
                "declare `maintainer-mode`",
            ),
            (
                "app mutator\nmaintainer-mode\nreview-pr \"Review\"\n",
                4,
                "set up a `chat` or `new-chat`",
            ),
            (
                "app calculator\nreview-pr \"Review\"\n",
                3,
                "declare `app mutator`",
            ),
        ],
    );
}

/// A failed footage app fails the current line once no action waits on it (e.g. Mutator's role
/// exiting after Restart SeedDesk), regardless of whether the process exits before the next clock
/// tick.
#[test]
fn a_footage_application_that_stopped_fails_the_line_once_nothing_waits_for_it() {
    seeddesk_test_seal::seal_test!();
    let text = "display 320x240@30\nlead-in 100ms\nwait 100ms\nwait 100ms\n";
    let script = script::parse(text).unwrap();
    let Err(error) =
        player::record_after_a_footage_failure(&script, text, "the hand confirmed a restart")
    else {
        panic!("the recording went on past the application's failure");
    };
    let error = format!("{error:#}");
    assert!(
        error.contains("script line 3") && error.contains("the hand confirmed a restart"),
        "{error}"
    );
}

#[test]
fn presses_are_recorded_with_when_and_where_and_a_hidden_pointer_is_said() {
    seeddesk_test_seal::seal_test!();
    let text = "display 320x240@30\nlead-in 100ms\npointer hidden\nmark start\nmove 100,80\npress secondary\nwait 100ms\nrelease secondary\nclick\nwait 100ms\n";
    let (_, recording) = parse_and_record(text);
    let sidecar = &recording.sidecar;
    assert_eq!(sidecar["pointer_hidden"], true);
    let presses = sidecar["presses"].as_array().unwrap();
    let read: Vec<(&str, f64, f64, serde_json::Value)> = presses
        .iter()
        .map(|press| {
            (
                press["button"].as_str().unwrap(),
                press["time"].as_f64().unwrap(),
                press["released"].as_f64().unwrap(),
                press["at"].clone(),
            )
        })
        .collect();
    assert_eq!(read.len(), 2, "{presses:?}");
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert_eq!(read[0].0, "secondary");
    assert!(near(read[0].1, 0.0) && near(read[0].2, 0.1), "{read:?}");
    assert_eq!(read[1].0, "primary");
    assert!(near(read[1].1, 0.1) && near(read[1].2, 0.17), "{read:?}");
    for press in &read {
        assert_eq!(press.3, serde_json::json!([100.0, 80.0]));
    }
    // The frames still say where the pointer is.
    let last = sidecar["frames"].as_array().unwrap().last().unwrap();
    assert_eq!(last["pointer"], serde_json::json!([100.0, 80.0]));
}

/// The keypad's keys are named as xkb names them, in any case, on every
/// layout, and any key can be held for a while.
#[test]
fn keypad_keys_are_named_and_a_key_is_held_for_a_while() {
    let script = script::parse(
        "display 320x240@30\nkeyboard de\nkey KP_8\nkey kp_5\nkey KP_Add\nkey ctrl+KP_Enter\nkey KP_6 for 1.5s\n",
    )
    .unwrap();
    let actions = action_items(&script);
    let tapped = |index: usize| match actions[index] {
        Action::Key(chord) => (chord.key, chord.modifiers.clone()),
        other => panic!("{other:?}"),
    };
    assert_eq!(tapped(0), (72, vec![]));
    assert_eq!(tapped(1), (76, vec![]));
    assert_eq!(tapped(2), (78, vec![]));
    assert_eq!(tapped(3), (96, vec![keyboard::LEFT_CTRL]));
    let Action::HoldKey { chord, held } = actions[4] else {
        panic!("{:?}", actions[4]);
    };
    assert_eq!((chord.key, *held), (77, Duration::from_millis(1500)));
    let german = Keyboard::of("de", "").unwrap();
    for (name, code) in [
        ("kp_0", 82),
        ("kp_9", 73),
        ("kp_subtract", 74),
        ("kp_multiply", 55),
        ("kp_divide", 98),
        ("kp_decimal", 83),
    ] {
        assert_eq!(german.named(name), Some((code, vec![])), "{name}");
    }
    assert_parse_errors_at(
        "display 320x240@30\n",
        &[
            ("key KP_10", 2, "KP_10 is no key"),
            ("key KP_8 for 0s", 2, "held for some time"),
            ("key KP_8 for", 2, "key KEY [for DURATION]"),
            ("key KP_8 4s", 2, "key KEY [for DURATION]"),
        ],
    );
}

/// With Mouse Keys on, a keypad key the hand holds moves the pointer while
/// the frames go on, gathering speed, and the hand goes on from where it
/// left the pointer.
#[test]
fn a_held_keypad_key_moves_the_pointer_with_mouse_keys_on() {
    use seeddesk_ui::accessibility::service::Change;
    seeddesk_test_seal::seal_test!();
    let text = "display 640x480@30\nlead-in 100ms\nmove 200,200\nmark before\nkey KP_6 for 1s\nmark after\nclick\nwait 100ms\n";
    let script = script::parse(text).unwrap();
    let recording =
        player::record_with_aids(&script, text, &[Change::MouseKeys { on: true }]).unwrap();
    let sidecar = &recording.sidecar;
    let pointer = |mark: &str| {
        let frame = &sidecar["frames"][mark_frame(sidecar, mark)]["pointer"];
        (frame[0].as_f64().unwrap(), frame[1].as_f64().unwrap())
    };
    let (before, after) = (pointer("before"), pointer("after"));
    assert_eq!(before, (200.0, 200.0));
    assert!(
        after.0 > before.0 + 150.0 && after.1 == before.1,
        "a second of 6 moves the pointer right, faster as it is held: {before:?} → {after:?}"
    );
    let keys = sidecar["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert_eq!(keys[0]["key"], "kp_6");
    let presses = sidecar["presses"].as_array().unwrap();
    assert_eq!(
        presses[0]["at"],
        serde_json::json!([after.0, after.1]),
        "the hand clicks where the keypad left the pointer"
    );
}

/// With dwell clicking on, the hand resting on the bar's menu button opens
/// the Start menu without a press: the recorder's pointer moves as a
/// person's mouse does, which dwell clicking requires before it clicks.
#[test]
fn the_hand_resting_on_the_menu_button_clicks_with_dwell_clicking_on() {
    use seeddesk_ui::accessibility::dwell::DwellSettings;
    use seeddesk_ui::accessibility::service::Change;
    seeddesk_test_seal::seal_test!();
    let text = "display 640x480@30\nlead-in 100ms\nmark start\nglide control button \"Menu\" over 600ms\nmark arrived\nwait 2s\nmark rested\n";
    let script = script::parse(text).unwrap();
    let dwell = Change::Dwell {
        settings: DwellSettings {
            on: true,
            ..DwellSettings::default()
        },
    };
    let recording = player::record_with_aids(&script, text, &[dwell]).unwrap();
    let sidecar = &recording.sidecar;
    assert_eq!(
        sidecar["presses"],
        serde_json::json!([]),
        "no button pressed"
    );
    let desktop_controls = |mark: &str| {
        layout_for_frame(sidecar, mark_frame(sidecar, mark))["controls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|control| control["source"] == "desktop")
            .count()
    };
    assert_eq!(
        desktop_controls("arrived"),
        desktop_controls("start"),
        "nothing opens while the hand moves"
    );
    assert!(
        desktop_controls("rested") > desktop_controls("arrived"),
        "resting on the menu button opened the Start menu"
    );
}

/// Regression test for a race where Enter in the Start menu was judged before the broker's worker
/// thread finished preparing a catalogued image-app launch (Calculator) on a loaded machine.
#[test]
fn enter_in_the_start_menu_is_judged_once_the_launch_worker_has_answered() {
    seeddesk_test_seal::seal_test!();
    let text = "\ndisplay 960x720@30\nlead-in 300ms\napp calculator\nopen \"Calculator\"\n";
    let script = script::parse(text).unwrap();
    player::play_with_late_launch_answers(&script, text)
        .unwrap_or_else(|error| panic!("{error:#}"));
}

#[test]
fn eases_start_still_end_still_and_run_monotonically() {
    for ease in [Ease::LINEAR, Ease::IN_OUT, Ease::IN, Ease::OUT] {
        assert_eq!(ease.at(0.0), 0.0);
        assert_eq!(ease.at(1.0), 1.0);
        let mut last = 0.0;
        for step in 1..=100 {
            let share = ease.at(f64::from(step) / 100.0);
            assert!(share >= last - 1e-12, "{ease:?} turns back at {step}");
            last = share;
        }
    }
    assert!((Ease::LINEAR.at(0.3) - 0.3).abs() < 1e-9);
    assert!(Ease::IN_OUT.at(0.1) < 0.1 && Ease::IN_OUT.at(0.9) > 0.9);
    assert!(Ease::IN.at(0.25) < 0.25 && Ease::OUT.at(0.25) > 0.25);
}

const DESKTOP_ONLY: &str = r#"
display 640x480@30
lead-in 500ms
mark desktop
glide 120,90
wait 200ms
key super
wait 300ms
type "set" cadence 60ms
wait 300ms
mark searched
key escape
wait 200ms
"#;

const HELPER: &str = "compositor::footage::tests::recorded_desktop_helper";
const HELPER_OUTPUT: &str = "SEEDDESK_FOOTAGE_HELPER_OUTPUT";
/// The script the helper records instead of [`DESKTOP_ONLY`].
const HELPER_SCRIPT: &str = "SEEDDESK_FOOTAGE_HELPER_SCRIPT";

/// Records `DESKTOP_ONLY` in a process of its own, as one `make footage`
/// does, and writes its frame digests and sidecar where the parent asked.
/// With a frame directory named, the whole recording is kept there too.
#[test]
#[ignore = "subprocess entry for the footage determinism test"]
fn recorded_desktop_helper() {
    seeddesk_test_seal::seal_test!();
    let output = std::path::PathBuf::from(std::env::var_os(HELPER_OUTPUT).unwrap());
    let kept = std::env::var_os("SEEDDESK_APP_FRAME_DIR").map(|directory| {
        let path = std::path::PathBuf::from(directory)
            .join("footage-determinism")
            .join(output.file_stem().unwrap());
        std::fs::create_dir_all(&path).unwrap();
        path
    });
    let text = std::env::var(HELPER_SCRIPT).unwrap_or_else(|_| DESKTOP_ONLY.to_owned());
    let script = script::parse(&text).unwrap();
    let recording = player::record(&script, &text, kept.as_deref()).unwrap();
    for (name, pixels) in &recording.marked {
        let take = output.file_stem().unwrap().to_str().unwrap();
        let picture = output.with_file_name(format!("{take}-{name}.rgba"));
        seeddesk_atomic_file::write(picture, pixels).unwrap();
    }
    seeddesk_atomic_file::write(
        &output,
        serde_json::to_vec(&serde_json::json!({
            "frames": recording.frames,
            "sidecar": recording.sidecar,
        }))
        .unwrap(),
    )
    .unwrap();
}

fn record_in_a_process_of_its_own(
    directory: &std::path::Path,
    take: &str,
    script: Option<&str>,
) -> serde_json::Value {
    let output = directory.join(format!("{take}.json"));
    let mut helper = std::process::Command::new(std::env::current_exe().unwrap());
    if let Some(script) = script {
        helper.env(HELPER_SCRIPT, script);
    }
    let status = helper
        .args([
            "--exact",
            HELPER,
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HELPER_OUTPUT, &output)
        // Each recording runs as a differently named account, which the
        // open Start menu would show if it came from the machine.
        .env("USER", format!("{take}-recording-account"))
        .status()
        .unwrap();
    assert!(status.success(), "the {take} recording failed: {status}");
    serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap()
}

#[test]
fn a_desktop_recording_is_frame_exact_and_says_where_things_are() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let first = record_in_a_process_of_its_own(directory.path(), "first", None);
    let second = record_in_a_process_of_its_own(directory.path(), "second", None);
    let digests = |take: &serde_json::Value| {
        take["frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|digest| digest.as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let (one, other) = (digests(&first), digests(&second));
    assert_eq!(one.len(), other.len());
    for (index, (one, other)) in one.iter().zip(&other).enumerate() {
        assert_eq!(one, other, "frame {index} differs between two recordings");
    }
    assert_eq!(first["sidecar"], second["sidecar"]);
    let sidecar = &first["sidecar"];
    let frames = sidecar["frames"].as_array().unwrap();
    assert_eq!(frames.len(), one.len());
    assert_eq!(sidecar["video"]["rate"]["numerator"], 30_000);
    assert_eq!(sidecar["video"]["frames"], frames.len());
    for (index, frame) in frames.iter().enumerate() {
        let time = frame["time"].as_f64().unwrap();
        assert!(
            (time - index as f64 / 30.0).abs() < 1e-9,
            "frame {index} at {time}"
        );
    }
    let marks = sidecar["marks"].as_array().unwrap();
    assert_eq!(marks[0]["name"], "desktop");
    assert_eq!(marks[0]["frame"], 0);
    assert_eq!(marks[1]["name"], "searched");
    let rested = frames
        .iter()
        .find(|frame| frame["time"].as_f64().unwrap() > 0.75)
        .unwrap();
    assert_eq!(rested["pointer"], serde_json::json!([120.0, 90.0]));
    let searched = mark_frame(sidecar, "searched");
    let controls = |frame: usize| {
        layout_for_frame(sidecar, frame)["controls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|control| control["source"] == "desktop")
            .count()
    };
    assert!(
        controls(searched) > controls(0),
        "the open Start menu adds its controls to the layout"
    );
    assert_ne!(one[0], one[searched]);
}

#[test]
fn the_hands_keys_reach_the_sidecar() {
    seeddesk_test_seal::seal_test!();
    let (script, recording) = parse_and_record(
        "display 320x240@30\nlead-in 100ms\nkeyboard de\ntype \"Größer @\" cadence 100ms\nkey ctrl+shift+t\nkey super\nwait 100ms\n",
    );
    assert_eq!(script.keyboard.layout, "de");
    let keys = recording.sidecar["keys"].as_array().unwrap();
    let named: Vec<(&str, Vec<&str>)> = keys
        .iter()
        .map(|key| {
            (
                key["key"].as_str().unwrap(),
                key["modifiers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|modifier| modifier.as_str().unwrap())
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        named,
        [
            ("G", vec!["shift"]),
            ("r", vec![]),
            ("ö", vec![]),
            ("ß", vec![]),
            ("e", vec![]),
            ("r", vec![]),
            ("space", vec![]),
            ("@", vec!["altgr"]),
            ("t", vec!["ctrl", "shift"]),
            ("super", vec![]),
        ]
    );
    let times: Vec<f64> = keys
        .iter()
        .map(|key| key["time"].as_f64().unwrap())
        .collect();
    assert_eq!(times[0], 0.0);
    assert!(times.windows(2).all(|pair| pair[0] <= pair[1]), "{times:?}");
    // Nothing the desktop does by itself on the way up is one of its sounds.
    assert_eq!(recording.sidecar["sounds"], serde_json::json!([]));
}

/// Sidecar records build/commit to distinguish SeedDesk states, omitting commit for unversioned
/// builds.
#[test]
fn the_sidecar_names_the_seeddesk_it_shows() {
    use super::sidecar::SeedDesk;
    seeddesk_test_seal::seal_test!();
    let commit = "0123456789abcdef0123456789abcdef01234567";
    for (build, named) in [
        (commit.to_owned(), Some(commit)),
        (format!("{commit}-dirty"), Some(commit)),
        ("unidentified-build".to_owned(), None),
        (commit[..12].to_owned(), None),
    ] {
        let mut expected = serde_json::json!({ "build": build });
        if let Some(named) = named {
            expected["commit"] = named.into();
        }
        assert_eq!(
            serde_json::to_value(SeedDesk::of_build(&build)).unwrap(),
            expected
        );
    }
    let (_, recording) = parse_and_record("display 320x240@30\nlead-in 100ms\nwait 100ms\n");
    assert_eq!(recording.sidecar["version"], 1);
    assert_eq!(
        recording.sidecar["seeddesk"],
        serde_json::to_value(SeedDesk::of_build(crate::build_id())).unwrap()
    );
    // The test runner names the checkout's commit to every test executable.
    let shown = recording.sidecar["seeddesk"]["commit"].as_str().unwrap();
    assert!(crate::build_id().starts_with(shown) && shown.len() == 40);
}

#[test]
fn a_missed_control_lists_what_the_screen_shows_and_keeps_the_failure() {
    seeddesk_test_seal::seal_test!();
    let text = "display 640x480@30\nlead-in 300ms\nkey super\nwait 400ms\nmark open\nclick control button \"Not a button anywhere\"\nwait 1s\n";
    let script = script::parse(text).unwrap();
    let output = tempfile::tempdir().unwrap();
    let error = format!(
        "{:#}",
        player::record_without_video(&script, text, output.path())
            .err()
            .expect("the line fails")
    );
    assert!(error.contains("script line 6"), "{error}");
    assert!(
        error.contains(
            "the button \"Not a button anywhere\" is not on the screen; the screen shows:"
        ),
        "{error}"
    );
    let sidecar: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.path().join("footage.json")).unwrap())
            .unwrap();
    assert_eq!(sidecar["incomplete"], true);
    let frames = sidecar["frames"].as_array().unwrap();
    assert_eq!(sidecar["video"]["frames"], frames.len());
    assert!(output.path().join("marks/failed.png").is_file());
    assert!(output.path().join("marks/open.png").is_file());
    // The buttons of the frame the line failed after are the ones named,
    // in the order the inventory lists them.
    let layout = layout_for_frame(&sidecar, frames.len() - 1);
    let first = layout["controls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|control| control["role"] == "button")
        .expect("the desktop shows a button");
    let named = format!(
        "\n  {} button {:?} in ",
        first["source"].as_str().unwrap(),
        first["label"].as_str().unwrap()
    );
    assert!(error.contains(&named), "{named:?} is not in: {error}");
}

#[test]
fn the_machines_radios_and_the_bars_edge_read() {
    let script = script::parse(
        "display 640x480@30\n\
         wifi \"Werkstatt\" signal 64\n\
         bluetooth off\n\
         bar left\n\
         wait 1s\n\
         bluetooth on\n",
    )
    .unwrap();
    assert_eq!(
        script.radios.labels(),
        [
            "Network: Werkstatt · Wireless · 64% · Internet reachable",
            "Bluetooth: Bluetooth is off",
        ]
    );
    assert_eq!(script.bar.as_deref(), Some("left"));
    assert_eq!(script.actions[1].item, Action::Bluetooth(true));
    let plain = script::parse("display 640x480@30\nwifi Home\n").unwrap();
    assert_eq!(plain.radios.wireless.unwrap().signal, 80);
    assert_parse_errors_at(
        "display 640x480@30\n",
        &[
            ("wait 1s\nbluetooth on", 3, "no Bluetooth adapter to switch"),
            ("bluetooth maybe", 2, "neither on nor off"),
            ("wifi \"A\" signal 140", 2, "0 to 100"),
            ("wifi \"\"", 2, "no network name"),
            ("bar middle", 2, "`left`"),
            ("wait 1s\nbar left", 3, "before the first action"),
            ("wait 1s\nwifi A", 3, "before the first action"),
        ],
    );
}

#[test]
fn the_bar_reads_the_recorded_machines_radios_on_the_scripts_edge() {
    seeddesk_test_seal::seal_test!();
    let (_, recording) = parse_and_record(
        "display 1280x800@30\nlead-in 200ms\nwifi \"Werkstatt\" signal 64\nbluetooth off\nbar left\nmark off\nwait 1s\nbluetooth on\nmark on\nwait 100ms\n",
    );
    let sidecar = &recording.sidecar;
    let controls_at = |mark: &str| {
        layout_for_frame(sidecar, mark_frame(sidecar, mark))["controls"]
            .as_array()
            .unwrap()
    };
    fn labelled<'a>(
        controls: &'a [serde_json::Value],
        label: &str,
    ) -> Option<&'a serde_json::Value> {
        controls.iter().find(|control| control["label"] == label)
    }
    let off = controls_at("off");
    let network = labelled(
        off,
        "Network: Werkstatt · Wireless · 64% · Internet reachable",
    )
    .unwrap_or_else(|| panic!("no connected network in {off:#?}"));
    assert!(
        labelled(off, "Bluetooth: Bluetooth is off").is_some(),
        "{off:#?}"
    );
    assert!(
        network["rect"][0].as_f64().unwrap() < 100.0,
        "the bar is not on the left: {network}"
    );
    let on = controls_at("on");
    assert!(
        labelled(on, "Bluetooth: Bluetooth is on. Nothing connected").is_some(),
        "{on:#?}"
    );
    // Too soon after the bar read the radios, a switch is refused, naming
    // how long to wait, rather than waiting for a clock that stands still.
    let soon = "display 640x480@30\nlead-in 100ms\nbluetooth off\nwait 100ms\nbluetooth on\n";
    let error = player::record(&script::parse(soon).unwrap(), soon, None)
        .err()
        .expect("a switch at once is refused");
    assert!(
        format!("{error:#}").contains("reads them at most every"),
        "{error:#}"
    );
    assert_ne!(
        recording.frames[mark_frame(sidecar, "off")],
        recording.frames[mark_frame(sidecar, "on")],
        "switching Bluetooth changed no pixel"
    );
}

/// Regression test for a retained-texture bug under Conversation Pit at 150% scale: Start-menu
/// search changes overhanging the left edge cleared a matching band across the opaque bar (beside
/// tray, clock, and pointer trail) until the menu closed.
#[test]
fn the_bar_stays_whole_while_the_start_menu_is_searched() {
    seeddesk_test_seal::seal_test!();
    let (_, recording) = parse_and_record(
        "display 2880x1620@30 scale 150\ntheme conversation-pit\nlead-in 1s\nglide 1500,800 over 600ms\nwait 400ms\nkey super\nwait 300ms\ntype \"Calc\" cadence 80ms\nwait 100ms\nmark typed\nglide 200,500 over 400ms\nwait 100ms\nmark glided\n",
    );
    let width = recording.sidecar["video"]["width"].as_u64().unwrap() as usize;
    let height = recording.sidecar["video"]["height"].as_u64().unwrap() as usize;
    // The bar is 34 logical pixels tall at 150 %, at the foot of the display;
    // no part of Conversation Pit's bar is black.
    let bar_rows = [height - 50, height - 25, height - 1];
    assert_eq!(recording.marked.len(), 2);
    for (name, pixels) in &recording.marked {
        let black = (0..width)
            .filter(|&x| {
                bar_rows.iter().all(|&y| {
                    let at = (y * width + x) * 4;
                    pixels[at..at + 3] == [0, 0, 0]
                })
            })
            .collect::<Vec<_>>();
        assert!(
            black.is_empty(),
            "the bar is black across its height at {} columns from x={:?} on at mark {name}",
            black.len(),
            black.first()
        );
    }
}

#[test]
fn saved_build_lines_give_settings_the_helpers_answer_and_nothing_without_them() {
    let text = "display 320x240@30\n\
        app settings\n\
        saved-build \"Theme Berghütte\" started 2026-12-20T09:15Z commit abc1234\n\
        saved-build \"Calmer notifications\" started 2026-12-23T18:20:00Z last-booted 2026-12-24T08:00:00Z current\n\
        saved-build \"Try a larger bar\" local-changes started 2026-12-23T19:05:00Z commit 0f1e2d3\n\
        open \"Settings\"\n";
    let parsed = script::parse(text).unwrap();
    assert_eq!(parsed.saved_builds.len(), 3);
    let settings = App {
        id: "settings".into(),
        repository: None,
    };
    let directory = tempfile::tempdir().unwrap();
    let failure = directory.path().join("footage-failure.txt");
    let program = |script: &script::Script| {
        player::footage_program(
            &settings,
            script,
            &failure,
            &player::RepositoryApps::default(),
            &[],
        )
        .unwrap()
    };
    let answer = program(&parsed)
        .environment_value(player::SAVED_BUILDS_VARIABLE)
        .expect("Settings is told the helper's answer")
        .clone();
    assert_eq!(answer, player::saved_builds_answer(&parsed).as_str());
    let answer: serde_json::Value = serde_json::from_str(answer.to_str().unwrap()).unwrap();
    assert_eq!(answer["version"], 1);
    assert_eq!(answer["in_live_session"], true);
    assert_eq!(answer["root_state_pending"], false);
    let builds = answer["saved_builds"].as_array().unwrap();
    // In script order: the page sorts them, as it sorts the helper's answer.
    let summary: Vec<_> = builds
        .iter()
        .map(|build| {
            (
                build["commit_subject"].as_str().unwrap(),
                build["first_ran_at"].as_str().unwrap(),
                build["last_ran_at"].as_str().unwrap(),
                build["build_id"].as_str().unwrap(),
                build["acceptance"].as_str().unwrap(),
                build["is_active"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        &summary[..2],
        [
            (
                "Theme Berghütte",
                "2026-12-20T09:15:00Z",
                "2026-12-20T09:15:00Z",
                "abc1234",
                "gated",
                false
            ),
            (
                "Calmer notifications",
                "2026-12-23T18:20:00Z",
                "2026-12-24T08:00:00Z",
                summary[1].3,
                "gated",
                true
            ),
        ]
    );
    assert_eq!(summary[1].3.len(), 40, "a made-up commit is a whole one");
    assert_eq!(
        summary[2],
        (
            "Try a larger bar",
            "2026-12-23T19:05:00Z",
            "2026-12-23T19:05:00Z",
            "0f1e2d3-dirty",
            "dirty",
            false
        )
    );
    for build in builds {
        let id = build["saved_build_id"].as_str().unwrap();
        assert!(id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(build["root_state_id"], builds[0]["root_state_id"]);
        assert_eq!(build["requires_root_switch"], false);
        assert_eq!(build["root_state_available"], true);
        assert_eq!(build["live_restart_supported"], true);
        assert_eq!(build["is_pinned_loaded"], false);
    }
    assert_ne!(builds[0]["saved_build_id"], builds[1]["saved_build_id"]);
    assert_eq!(
        player::saved_builds_answer(&script::parse(text).unwrap()),
        player::saved_builds_answer(&parsed),
        "the same in every recording"
    );

    let loaded = script::parse(
        "display 320x240@30\napp settings\nsaved-build \"Old\" started 2026-12-01T10:00:00Z loaded untested\n",
    )
    .unwrap();
    let answer: serde_json::Value =
        serde_json::from_str(&player::saved_builds_answer(&loaded)).unwrap();
    assert_eq!(answer["saved_builds"][0]["is_active"], true);
    assert_eq!(answer["saved_builds"][0]["is_pinned_loaded"], true);
    assert_eq!(answer["saved_builds"][0]["acceptance"], "ungated");

    let plain = script::parse("display 320x240@30\napp settings\nopen \"Settings\"\n").unwrap();
    assert_eq!(
        program(&plain).environment_value(player::SAVED_BUILDS_VARIABLE),
        None
    );

    let eleven: String = (1..=11)
        .map(|day| format!("saved-build \"Build {day}\" started 2026-12-{day:02}T10:00:00Z\n"))
        .collect();
    assert_parse_errors_at(
        "display 320x240@30\napp settings\n",
        &[
            ("saved-build \"A\" commit abc1234\n", 3, "says when it `started`"),
            (
                "saved-build \"A\" started 2026-12-01T10:00Z last-booted 2026-11-30T10:00Z\n",
                3,
                "before it first started",
            ),
            (
                "saved-build \"A\" started 2026-13-01T10:00Z\n",
                3,
                "months run 01 to 12",
            ),
            (
                "saved-build \"A\" started 2026-12-01\n",
                3,
                "`started 2026-12-23T18:59:00Z`",
            ),
            (
                "saved-build \"A\" started 2026-12-01T10:00Z commit ABC1234\n",
                3,
                "lowercase hexadecimal",
            ),
            (
                "saved-build \"A\" started 2026-12-01T10:00Z tested untested\n",
                3,
                "once",
            ),
            (
                "saved-build \"A\" started 2026-12-01T10:00Z active\n",
                3,
                "`active` says nothing",
            ),
            (
                "saved-build \"A\" started 2026-12-01T10:00Z current\nsaved-build \"B\" started 2026-12-02T10:00Z loaded\n",
                4,
                "line 3 names it already",
            ),
            (&eleven, 13, "keeps 10 saved builds"),
            (
                "open \"Settings\"\nsaved-build \"A\" started 2026-12-01T10:00Z\n",
                4,
                "before the first action",
            ),
        ],
    );
    assert_parse_error(
        "display 320x240@30\napp calculator\nsaved-build \"A\" started 2026-12-01T10:00Z\n",
        Some(3),
        "declare `app settings`",
    );
}
