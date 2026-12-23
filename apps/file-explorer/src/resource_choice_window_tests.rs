use super::*;
use seeddesk_app_file_browser::keys::Key;
use seeddesk_app_file_browser::regional;
use seeddesk_app_file_browser::resource_choice::ProgramKind;
use seeddesk_app_file_browser::shell::test::TestWindow;

fn question() -> Question {
    Question {
        resource: Resource::Uri {
            uri: b"https://example.test/a%2Fb?q=a&b=c".to_vec(),
        },
        mime_type: "x-scheme-handler/https".into(),
        handlers: ["org.example.Alpha", "org.example.Beta"]
            .into_iter()
            .enumerate()
            .map(|(index, id)| Handler {
                kind: ProgramKind::Entry,
                program: id.into(),
                name: "Browser".into(),
                detail: String::new(),
                claims: true,
                default: index == 0,
                sandbox: None,
            })
            .collect(),
        writable: false,
        omitted: 0,
        remember: Default::default(),
    }
}

fn open(question: Question) -> TestWindow<ChoiceWindow> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new("Open with", WIDTH, HEIGHT),
        |_, window| {
            // Construction alone starts no worker and claims no ticket.
            // All tests stay on local selection/rendering paths. No Select,
            // Cancel or Acknowledge exchange is admitted by this fixture.
            let mut backend = Backend::new(
                "resource-choice:0123456789abcdef0123456789abcdef",
                RunWorkers::default(),
                Arc::new(|| {}),
            )
            .unwrap();
            backend.state = State::Choosing {
                question,
                selected: None,
                persist: false,
            };
            ChoiceWindow {
                backend,
                window,
                text: Text::new().unwrap(),
                size: (WIDTH, HEIGHT),
                remember: false,
                focus: Focus::Programs,
                hovered: None,
                pressed: None,
                programs: ScrollView::new(),
                message: ScrollView::new(),
                handed_off: false,
                last_release: None,
                refused: None,
                acknowledged: false,
                closing: false,
                preselected: false,
            }
        },
    )
}

#[test]
fn keyboard_and_pointer_choose_exact_same_named_handlers_and_keep_remember_focus() {
    let mut window = open(question());
    assert_eq!(window.app().selected(), Some(0));
    assert!(!window.app().remember);
    assert_eq!(window.app().focus, Focus::Programs);
    let programs = window
        .app()
        .with_layout(|_, _, placed| window.app().program_rows(placed.content));
    let alpha = window
        .app()
        .at(programs[0].1.middle().0, programs[0].1.middle().1)
        .unwrap();
    let beta = window
        .app()
        .at(programs[1].1.middle().0, programs[1].1.middle().1)
        .unwrap();
    // Inspection is the same label painting uses, distinguishing two programs
    // whose friendly names happen to be identical.
    assert!(serde_json::to_string(&alpha)
        .unwrap()
        .contains("org.example.Alpha"));
    assert!(serde_json::to_string(&beta)
        .unwrap()
        .contains("org.example.Beta"));

    window
        .press_key(Key::Down)
        .press_key(Key::Tab)
        .press_key(Key::Space);
    assert_eq!(window.app().focus, Focus::Remember);
    assert!(window.app().remember);
    assert!(matches!(
        &window.app().backend.state,
        State::Choosing {
            selected: Some(1),
            persist: true,
            ..
        }
    ));
    window.press_key(Key::Tab);
    assert_eq!(window.app().focus, Focus::Answer(0));
    window.press_key(Key::Tab);
    assert_eq!(window.app().focus, Focus::Answer(1));
    window.chord(shell::test::SHIFT, shell::Keysym::Tab);
    assert_eq!(window.app().focus, Focus::Answer(0));

    window.hover(programs[0].1);
    assert_eq!(window.app().hovered, Some(Hit::Program(0)));
    window.click_in(programs[0].1);
    assert_eq!(window.app().focus, Focus::Programs);
    assert!(matches!(
        &window.app().backend.state,
        State::Choosing {
            selected: Some(0),
            persist: true,
            ..
        }
    ));
    let remember = window
        .app()
        .with_layout(|_, _, placed| window.app().remember_row(placed.content).unwrap());
    window.click_in(remember);
    assert_eq!(window.app().focus, Focus::Remember);
    assert!(matches!(
        &window.app().backend.state,
        State::Choosing {
            selected: Some(0),
            persist: false,
            ..
        }
    ));
    assert!(!window.app().backend.busy());
    assert!(
        !window.app().handed_off,
        "highlighting never dispatches a resource"
    );
}

#[test]
fn a_sandboxed_programs_file_says_whose_choice_it_keeps_or_offers_none() {
    let file = |remember: Remember| {
        let mut question = question();
        question.resource = Resource::File {
            path: b"/home/person/.var/app/org.example.Sandboxed/setup.msi".to_vec(),
            directory: false,
        };
        question.mime_type = "application/x-msi".into();
        question.remember = remember;
        question
    };
    let window = open(file(Remember::Caller {
        application: "org.example.Sandboxed".into(),
    }));
    let question = window.app().question().unwrap().clone();
    assert_eq!(
        remember_label(&question),
        "Always open application/x-msi files from org.example.Sandboxed with this program"
    );
    assert!(describe(&question).contains("The sandboxed program org.example.Sandboxed asked"));
    assert!(window
        .app()
        .with_layout(|_, _, placed| window.app().remember_row(placed.content))
        .is_some());

    let mut window = open(file(Remember::Never));
    assert!(window
        .app()
        .with_layout(|_, _, placed| window.app().remember_row(placed.content))
        .is_none());
    assert!(!window.app().ring().contains(&Focus::Remember));
    assert!(describe(window.app().question().unwrap()).contains("asks every time"));
    let remembered = open(file(Remember::ThisFile));
    assert!(remembered
        .app()
        .with_layout(|_, _, placed| remembered.app().remember_row(placed.content))
        .is_none());
    assert!(!remembered.app().ring().contains(&Focus::Remember));
    let described = describe(remembered.app().question().unwrap());
    assert!(
        described.starts_with("You opened this file."),
        "{described}"
    );
    assert!(
        described.contains("opens this same file next time"),
        "{described}"
    );
    window.press_key(Key::Down).press_key(Key::Tab);
    assert_eq!(window.app().focus, Focus::Answer(0));
    assert!(!window.app().remember);
    assert!(matches!(
        &window.app().backend.state,
        State::Choosing {
            selected: Some(1),
            persist: false,
            ..
        }
    ));
}

#[test]
fn an_empty_handler_list_explains_itself_and_keeps_cancel_as_the_only_answer() {
    let mut asked = question();
    asked.handlers.clear();
    let resource = asked.resource.clone();
    let mut window = open(asked);
    assert_eq!(window.app().question().unwrap().resource, resource);
    assert_eq!(window.app().selected(), None);
    assert_eq!(
        window.app().words().note.as_deref(),
        Some("No installed program says it can open this.")
    );
    assert_eq!(window.app().ring(), [Focus::Answer(0)]);
    assert!(window.app().enabled(Hit::Answer(0)));
    assert!(!window.app().enabled(Hit::Answer(1)));
    window.press_key(Key::Down).press_key(Key::Tab);
    assert_eq!(window.app().focus, Focus::Answer(0));
    let open = window.app().with_layout(|_, _, placed| placed.buttons[1]);
    window.click_in(open);
    assert!(!window.app().backend.busy());
    assert!(!window.app().handed_off);
    assert!(window.is_open(window.window()));

    // Inject the desktop's cancellation outcome rather than starting its
    // real Cancel transport. The ordinary poll then closes the window.
    window.app_mut().backend.state = State::Cancelled;
    assert_eq!(
        window.app().words().message,
        "Nothing was handed to a program."
    );
    let id = window.window();
    window.turn();
    assert!(!window.is_open(id));
}

#[test]
fn completion_failure_and_late_cancellation_never_claim_the_program_opened_anything() {
    let mut window = open(question());
    let choosing = window.frame();
    window.with(|app, desk| {
        app.backend.state = State::Completed {
            application: "Browser".into(),
            saved: false,
            warning: Some("The choice could not be saved: settings are read only.".into()),
        };
        desk.redraw(app.window);
    });
    let words = window.app().words();
    assert_eq!(words.title, "Handed over");
    assert_eq!(words.message, "SeedDesk handed it to Browser.");
    assert_eq!(
        words.complaint.as_deref(),
        Some("The choice could not be saved: settings are read only.")
    );
    assert!(
        window.is_open(window.window()),
        "a warning stays available to read"
    );
    assert_ne!(choosing, window.frame());

    window.with(|app, desk| {
        app.backend.state = State::Failed {
            reason: "The program refused the handoff.".into(),
        };
        desk.redraw(app.window);
    });
    let words = window.app().words();
    assert_eq!(words.message, "This did not finish as asked:");
    assert_eq!(
        words.complaint.as_deref(),
        Some("The program refused the handoff.")
    );
    assert!(window.is_open(window.window()));

    window.app_mut().handed_off = true;
    window.app_mut().backend.state = State::Cancelled;
    let words = window.app().words();
    assert!(words.message.contains("may already have been handed it"));
    assert!(words.message.contains("may still open it"));
    assert!(!words.message.contains("Nothing was handed"));
    window.turn();
}

fn file_question(path: &[u8], mime_type: &str) -> Question {
    let mut question = question();
    question.resource = Resource::File {
        path: path.to_vec(),
        directory: false,
    };
    question.mime_type = mime_type.into();
    question.remember = Remember::ThisFile;
    question
}

#[test]
fn a_direction_change_in_a_name_is_shown_by_its_code_point_after_the_warning() {
    let described = describe(&file_question(
        b"/home/person/Downloads/Rechnung\xE2\x80\xAEfdp.exe",
        "application/x-msdownload",
    ));
    let lines: Vec<_> = described.split('\n').collect();
    assert_eq!(lines.len(), 4, "{described}");
    assert_eq!(lines[0], "You opened this file.");
    assert!(
        lines[1].starts_with("The program that opens a file of this kind runs it"),
        "{described}"
    );
    assert_eq!(lines[2], "Kind: application/x-msdownload");
    assert_eq!(
        lines[3],
        r"File: /home/person/Downloads/Rechnung\u{202e}fdp.exe"
    );
    assert!(described
        .chars()
        .all(|c| c == '\n' || !c.is_control() && !hidden_characters::is_hidden(c)));
}

#[test]
fn line_breaks_in_a_path_add_no_lines_to_the_question() {
    let mut path = b"/home/person/x.png\nKind: image/png".to_vec();
    path.extend([b'\n'; 200]);
    path.extend(b"/payload.exe");
    let described = describe(&file_question(&path, "application/x-msdownload"));
    let lines: Vec<_> = described.split('\n').collect();
    assert_eq!(lines.len(), 4, "{described}");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("Kind:"))
            .count(),
        1
    );
    assert!(lines[3].starts_with("File: "), "{described}");
    assert!(lines[3].ends_with("/payload.exe"), "{described}");
}

#[test]
fn a_long_path_is_cut_in_the_middle_and_keeps_its_end() {
    let shown = |path: &str| {
        let described = describe(&file_question(path.as_bytes(), "text/plain"));
        let last = described.rsplit('\n').next().unwrap();
        last.strip_prefix("File: ").unwrap().to_owned()
    };
    let ending = "/setup.exe";
    let long = format!("/{}{ending}", "a".repeat(4_000 - 1 - ending.len()));
    assert_eq!(long.len(), 4_000);
    let cut = shown(&long);
    assert!(cut.ends_with(ending), "{cut}");
    assert!(cut.contains('…'), "{cut}");
    assert!(cut.chars().count() <= 221, "{cut}");

    // Named characters count as they are shown, and none is cut in two.
    let hidden = format!("/{}{ending}", "\u{202E}".repeat(1_000));
    let cut = shown(&hidden);
    let (start, end) = cut.split_once('…').unwrap();
    assert!(start.chars().count() <= 60 && end.chars().count() <= 160);
    assert_eq!(start, format!("/{}", r"\u{202e}".repeat(7)));
    assert_eq!(end, format!("{}{ending}", r"\u{202e}".repeat(18)));

    let fits = format!("/{}", "a".repeat(220));
    assert_eq!(shown(&fits), fits);
    let named = format!("/{}\u{202E}", "a".repeat(212));
    assert_eq!(shown(&named), format!(r"/{}\u{{202e}}", "a".repeat(212)));
    assert!(shown(&format!("{fits}a")).contains('…'));
}

#[test]
fn a_long_message_scrolls_under_the_wheel_and_leaves_the_program_list_alone() {
    let mut asked = question();
    let mut link = "https://example.test/".to_owned();
    link.push_str(&"a".repeat(2_000 - link.len()));
    asked.resource = Resource::Uri {
        uri: link.into_bytes(),
    };
    let mut window = open(asked);
    let message = window.app().with_layout(|_, _, placed| {
        assert!(placed
            .lines
            .iter()
            .all(|(_, line)| line != dialog::MORE_HINT));
        assert!(placed.message_max_scroll > 0);
        assert_eq!(placed.message_first, 0);
        placed.message
    });
    window.hover(message).wheel(2, false);
    let (first, furthest, bar) = window.app().with_layout(|_, _, placed| {
        (
            placed.message_first,
            placed.message_max_scroll,
            placed.message_bar,
        )
    });
    assert!(first > 0);
    assert_eq!(window.app().programs.offset(), 0);

    // The scrollbar reaches the rest, and lights no program on the way.
    let (x, y) = bar.thumb.middle();
    window.drag((x, y), (x, y + f64::from(HEIGHT)), 2);
    assert_eq!(
        window
            .app()
            .with_layout(|_, _, placed| placed.message_first),
        furthest
    );
    assert!(!window.app().message.held());
    assert_eq!(window.app().selected(), Some(0));
}

fn many(count: usize, remember: Remember) -> Question {
    let mut asked = question();
    asked.remember = remember;
    asked.handlers = (0..count)
        .map(|index| Handler {
            kind: ProgramKind::Entry,
            program: format!("org.example.Program{index:02}"),
            name: format!("Program {index:02}"),
            detail: String::new(),
            claims: true,
            default: index == 0,
            sandbox: None,
        })
        .collect();
    asked
}

#[test]
fn a_long_program_list_has_a_scrollbar_that_moves_it_and_chooses_nothing() {
    let mut window = open(many(40, Remember::Default));
    let bar = |window: &TestWindow<ChoiceWindow>| {
        window
            .app()
            .with_layout(|_, _, placed| window.app().program_bar(placed.content))
    };
    let first = |window: &TestWindow<ChoiceWindow>| {
        window
            .app()
            .with_layout(|_, _, placed| window.app().program_rows(placed.content)[0].0)
    };
    assert!(bar(&window).is_shown());
    assert_eq!(first(&window), 0);
    let (x, y) = bar(&window).thumb.middle();
    window.drag((x, y), (x, y + f64::from(HEIGHT)), 3);
    let extent = window
        .app()
        .with_layout(|_, _, placed| window.app().extent(placed.content));
    assert_eq!(first(&window), extent.furthest());
    assert_eq!(
        window.app().selected(),
        Some(0),
        "scrolling chooses nothing"
    );
    assert!(!window.app().programs.held());

    // The keys bring the chosen program back into sight.
    window.press_key(Key::Down);
    assert_eq!(window.app().selected(), Some(1));
    assert_eq!(first(&window), 1);

    // A short list shows no bar, and its rows are as wide as a long one's.
    let wide = |window: &TestWindow<ChoiceWindow>| {
        window
            .app()
            .with_layout(|_, _, placed| window.app().program_rows(placed.content)[0].1.width)
    };
    let short = open(many(2, Remember::Default));
    assert!(!bar(&short).is_shown());
    assert_eq!(wide(&short), wide(&window));
}

#[test]
fn no_room_is_kept_for_a_box_that_is_not_offered() {
    let height = |remember| {
        let window = open(many(2, remember));
        let height = window
            .app()
            .with_layout(|_, _, placed| placed.content.height);
        height
    };
    let rows = 2 * theme::row_height();
    assert_eq!(height(Remember::Never), rows);
    assert_eq!(
        height(Remember::Default),
        rows + theme::row_height() + theme::role_gap()
    );
}

#[test]
fn space_presses_the_focused_button_once() {
    let mut window = open(question());
    let id = window.window();
    window.app_mut().backend.state = State::Failed {
        reason: "The program refused the handoff.".into(),
    };
    // Nothing is sent to a desktop from here.
    window.app_mut().acknowledged = true;
    window.app_mut().focus = Focus::Answer(0);
    window.press_key(Key::Space);
    window.turn();
    assert!(!window.is_open(id));
}

#[test]
fn the_window_speaks_the_chosen_language_and_follows_it_while_open() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(Snapshot::default());
        }
    }
    let _restore = Restore;
    let mut asked = many(40, Remember::Default);
    asked.resource = Resource::File {
        path: b"/home/person/Dokumente/Bericht.pdf".to_vec(),
        directory: false,
    };
    asked.mime_type = "application/pdf".into();
    asked.writable = true;
    asked.omitted = 3;
    let mut window = open(asked);
    window.press_key(Key::End);
    let mut larger = Snapshot::default();
    larger.preferences.text_size = TextSize::LARGEST;
    window.change_appearance(larger);
    let german = regional::Preferences {
        language: regional::Language::German,
        ..Default::default()
    };
    regional::with_preferences(&german, || speaks_german(&mut window));
}

#[track_caller]
fn speaks_german(window: &mut TestWindow<ChoiceWindow>) {
    window.regional_changed(true).repaint();
    assert_eq!(window.title(), "Öffnen mit");
    let words = window.app().words();
    assert_eq!(
        words.message,
        "Ein Programm möchte diese Datei öffnen.\nTyp: application/pdf\n\
         Das gewählte Programm darf diese Datei ändern.\n\
         Datei: /home/person/Dokumente/Bericht.pdf"
    );
    assert_eq!(
        words.note.as_deref(),
        Some("3 weitere Programme fehlen in dieser Liste.")
    );
    assert_eq!(
        words
            .answers
            .iter()
            .map(|(_, button)| button.label)
            .collect::<Vec<_>>(),
        ["Abbrechen", "Öffnen"]
    );
    assert_eq!(
        remember_label(window.app().question().unwrap()),
        "Dateien vom Typ application/pdf immer mit diesem Programm öffnen"
    );
    // The chosen program is still in sight although fewer rows fit.
    assert!(window.app().with_layout(|_, _, placed| window
        .app()
        .program_rows(placed.content)
        .iter()
        .any(|(index, _)| *index == 39)));
}
