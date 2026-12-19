use super::*;
use crate::view::fixtures::catalog_fixture;
use seeddesk_mutator_paint::test_support::test_font;

fn panel(tab: TestJobsTab) -> TestJobsPanel {
    let mut panel = TestJobsPanel {
        tab,
        ..TestJobsPanel::default()
    };
    panel.adopt_catalog(Ok(catalog_fixture()));
    panel
}

fn file_index(panel: &TestJobsPanel, path: &str) -> usize {
    let Some(Ok(catalog)) = &panel.catalog else {
        panic!("the catalog is read");
    };
    catalog
        .files
        .iter()
        .position(|file| file.path == path)
        .unwrap()
}

fn job_index(panel: &TestJobsPanel, id: &str) -> usize {
    let Some(Ok(catalog)) = &panel.catalog else {
        panic!("the catalog is read");
    };
    catalog.jobs.iter().position(|job| job.id == id).unwrap()
}

const WIDTH: i32 = 1000;

fn texts(panel: &TestJobsPanel, width: i32) -> Vec<String> {
    test_jobs_lines(panel, &|_| None, &test_font(), width)
        .iter()
        .map(TestJobsLine::describe)
        .collect()
}

fn files_only(text: &[String]) -> Vec<String> {
    text.iter()
        .filter(|line| line.starts_with("> ") || line.starts_with("v "))
        .cloned()
        .collect()
}

#[test]
fn the_files_page_ranks_every_file_by_the_jobs_a_change_to_it_starts() {
    let mut panel = panel(TestJobsTab::Files);
    let text = texts(&panel, WIDTH);
    assert!(
        text[0].starts_with("7 files the canonical checkout tracks."),
        "{text:#?}"
    );
    assert_eq!(
        files_only(&text),
        [
            "> Makefile | 6 | hub",
            "> src/x.rs | 4",
            "> src/x_tests.rs | 3 | test",
            "> TestJobDefinitions.json | depends on the edit",
            "> src/tjm.json | depends on the edit",
            "> src/unmapped.rs | no entry",
            "> tjm.json | depends on the edit",
        ],
        "most jobs first; the files no one number describes last, by path"
    );
    panel.file_order = FileOrder::Path;
    assert_eq!(
        files_only(&texts(&panel, WIDTH)),
        [
            "> Makefile | 6 | hub",
            "> TestJobDefinitions.json | depends on the edit",
            "> src/tjm.json | depends on the edit",
            "> src/unmapped.rs | no entry",
            "> src/x.rs | 4",
            "> src/x_tests.rs | 3 | test",
            "> tjm.json | depends on the edit",
        ]
    );
    let lines = test_jobs_lines(&panel, &|_| None, &test_font(), WIDTH);
    let ranks: Vec<(String, usize)> = lines
        .iter()
        .filter_map(|line| match line {
            TestJobsLine::File(file) => Some((file.path.clone(), file.rank)),
            _ => None,
        })
        .collect();
    assert_eq!(
        ranks[4],
        ("src/x.rs".to_owned(), 2),
        "a file keeps its rank by jobs whatever order the page shows"
    );
}

#[test]
fn an_unfolded_file_names_its_jobs_and_what_they_depend_on() {
    let mut panel = panel(TestJobsTab::Files);
    panel.unfolded.insert(file_index(&panel, "src/x_tests.rs"));
    let text = texts(&panel, WIDTH);
    let at = text
        .iter()
        .position(|line| line.starts_with("v src/x_tests.rs"))
        .expect("the unfolded file is listed");
    assert_eq!(
        text[at + 1..at + 8],
        [
            "A change makes 3 jobs pending: 1 its entry names, and 2 those depend on.",
            "It is a test file: a change to it also asks the Flake Gate for five runs of every tests job its entry names.",
            "Named by its entry  1",
            "tests-x",
            "What those depend on  2",
            "build-a, build-b",
            "",
        ]
    );
    assert_eq!(
        text[at + 9],
        "> TestJobDefinitions.json | depends on the edit",
        "the next file follows its card"
    );

    let mut hub = self::panel(TestJobsTab::Files);
    hub.unfolded.insert(file_index(&hub, "Makefile"));
    let text = texts(&hub, WIDTH);
    assert!(
        text.contains(&"A change makes 6 jobs pending: 6 its entry names through @all.".to_owned()),
        "{text:#?}"
    );
    assert!(
        text.contains(&"build-a, build-b, fmt-q".to_owned()),
        "jobs stand by kind, then name, three to a row at this width: {text:#?}"
    );
    assert!(
        text.contains(&"tests-x, tests-y, vm-z".to_owned()),
        "{text:#?}"
    );

    let mut unmapped = self::panel(TestJobsTab::Files);
    unmapped
        .unfolded
        .insert(file_index(&unmapped, "src/unmapped.rs"));
    unmapped.unfolded.insert(file_index(&unmapped, "tjm.json"));
    let text = texts(&unmapped, 4000);
    assert!(text.contains(
        &"No entry describes this file: src/tjm.json has no entry for it. Every gate stops at the mapping check until one does."
            .to_owned()
    ));
    assert!(text.contains(
        &"A Test Jobs configuration file. An edit to it makes pending exactly the jobs whose definitions or entries it changes, so no one number describes it."
            .to_owned()
    ));
}

#[test]
fn a_press_on_a_file_unfolds_it_and_a_press_on_its_job_goes_to_the_definition() {
    let font = test_font();
    let mut panel = panel(TestJobsTab::Files);
    let x_tests = file_index(&panel, "src/x_tests.rs");
    panel.unfolded.insert(x_tests);
    let layout = test_jobs_layout(&panel, &|_| None, &font, 260, 1400, 900, 40);
    let rows: Vec<(usize, Area)> = layout
        .buttons
        .iter()
        .filter_map(|(action, area, _)| match action {
            TestJobsAction::File(file) => Some((*file, *area)),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 7, "every file showing is a control");
    for (file, area) in &rows {
        let (line_area, line) = layout
            .lines
            .iter()
            .find(|(line_area, _)| line_area == area)
            .expect("a file's control is its whole row");
        assert!(
            matches!(line, TestJobsLine::File(drawn) if drawn.file == *file && line_area == area)
        );
    }
    let chips: Vec<(usize, Area, String)> = layout
        .buttons
        .iter()
        .filter_map(|(action, area, label)| match action {
            TestJobsAction::Definition(job) => Some((*job, *area, label.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        chips
            .iter()
            .map(|(job, _, label)| (*job, label.as_str()))
            .collect::<Vec<_>>(),
        [
            (job_index(&panel, "tests-x"), "tests-x"),
            (job_index(&panel, "build-a"), "build-a"),
            (job_index(&panel, "build-b"), "build-b"),
        ]
    );
    for (_, area, _) in &chips {
        let (line_area, _) = layout
            .lines
            .iter()
            .find(|(line_area, line)| {
                matches!(line, TestJobsLine::Chips(_))
                    && area.y >= line_area.y
                    && area.y + area.height <= line_area.y + line_area.height
            })
            .expect("a job's control stands on the row that draws it");
        assert!(area.x >= line_area.x && area.x + area.width <= line_area.x + line_area.width);
    }
    assert_eq!(
        layout.cards.len(),
        1,
        "the unfolded file and its jobs stand in one card"
    );
    let sorts: Vec<TestJobsAction> = layout
        .buttons
        .iter()
        .filter(|(action, _, _)| matches!(action, TestJobsAction::SortFilesBy(_)))
        .map(|(action, _, _)| *action)
        .collect();
    assert_eq!(
        sorts,
        [
            TestJobsAction::SortFilesBy(FileOrder::Path),
            TestJobsAction::SortFilesBy(FileOrder::Jobs)
        ]
    );
}

#[test]
fn the_definitions_page_shows_every_job_by_kind_and_a_jump_lands_on_its_card() {
    let font = test_font();
    let mut panel = panel(TestJobsTab::Definitions);
    let text = texts(&panel, WIDTH);
    assert!(
        text[0]
            .starts_with("6 jobs: SeedDesk declares 6 in TestJobDefinitions.json, and its apps 0"),
        "{text:#?}"
    );
    assert!(text.contains(&"2 build · 1 format · 2 tests · 1 vm".to_owned()));
    let sections: Vec<&str> = text
        .iter()
        .filter(|line| line.contains(" · ") && line.contains(" | "))
        .map(String::as_str)
        .collect();
    assert_eq!(
        sections,
        [
            "Build · 2 | Compile what other jobs run. Another gate's pass never skips one.",
            "Format · 1 | Check rustfmt formatting, one package each. They never wait for the pool.",
            "Tests · 2 | Rust test executables and Python test modules.",
            "VM · 1 | Boot a fresh SeedDesk guest and run acceptance cases in it.",
        ]
    );
    let card = text
        .iter()
        .position(|line| line.starts_with("build-b | build"))
        .unwrap();
    assert_eq!(
        text[card..card + 8],
        [
            "build-b | build | named by 0 | started by 3",
            "Builds the second half on top of the first.",
            "another gate's pass never skips it, @all",
            "Needs  1",
            "build-a",
            "Needed by  2",
            "tests-x, vm-z",
            "",
        ]
    );

    let tests_x = job_index(&panel, "tests-x");
    let line = definition_line(&panel, &font, test_jobs_page_width(260, 1400), tests_x)
        .expect("the job has a card");
    panel.scroll = line;
    panel.highlighted = Some(tests_x);
    // A window short enough that every card below still fills the list, so
    // nothing holds the page back from the scroll the jump asks for.
    let layout = test_jobs_layout(&panel, &|_| None, &font, 260, 1400, 400, 40);
    let (first, _) = &layout.lines[0];
    assert!(matches!(
        &layout.lines[0].1,
        TestJobsLine::DefinitionTitle(title) if title.job == tests_x
    ));
    let highlight = layout.highlight.expect("the card it jumped to is outlined");
    assert_eq!(highlight.y, first.y, "and stands at the top of the list");
    assert!(layout.cards.contains(&highlight));
    panel.scroll = line + 1;
    let layout = test_jobs_layout(&panel, &|_| None, &font, 260, 1400, 400, 40);
    assert_eq!(
        layout.highlight.map(|area| area.y < layout.list.y),
        Some(true),
        "a card scrolled partly above the list keeps its outline where it really stands"
    );
    panel.highlighted = Some(job_index(&panel, "tests-y"));
    panel.scroll = line;
    assert!(
        test_jobs_layout(&panel, &|_| None, &font, 260, 1400, 400, 40)
            .highlight
            .is_none_or(|area| area.y > layout.list.y),
        "only the card it jumped to is outlined"
    );
}

#[test]
fn a_description_wraps_within_its_card_at_every_width() {
    let font = test_font();
    let panel = panel(TestJobsTab::Definitions);
    let descriptions = |width: i32| -> Vec<String> {
        test_jobs_lines(&panel, &|_| None, &font, width)
            .into_iter()
            .skip_while(|line| {
                !matches!(line, TestJobsLine::DefinitionTitle(title) if title.id == "tests-x")
            })
            .skip(1)
            .map_while(|line| match line {
                TestJobsLine::Description(text) => Some(text),
                _ => None,
            })
            .collect()
    };
    let wide = descriptions(1400);
    let narrow = descriptions(500);
    assert!(narrow.len() > wide.len(), "{wide:?} {narrow:?}");
    assert_eq!(wide.join(" "), narrow.join(" "), "wrapping loses no word");
    for line in &narrow {
        assert!(
            text_width(&font, line, description_size()) <= (500 - 2 * content_inset()) as f32,
            "{line}"
        );
    }
    assert_eq!(
        descriptions(1400),
        wide,
        "a width read again gives the same lines"
    );
}

#[test]
fn a_page_says_while_its_catalog_is_read_and_when_it_could_not_be() {
    for tab in [TestJobsTab::Files, TestJobsTab::Definitions] {
        let mut panel = TestJobsPanel {
            tab,
            ..TestJobsPanel::default()
        };
        assert_eq!(texts(&panel, WIDTH).len(), 1);
        assert!(texts(&panel, WIDTH)[0].starts_with("Reading"));
        panel.adopt_catalog(Err("git ls-files failed".to_owned()));
        assert_eq!(
            texts(&panel, WIDTH),
            ["The files and their jobs could not be read: git ls-files failed"]
        );
    }
}

#[test]
fn panels_localization_root_description_identity_and_wrapping_refresh_keep_external_bytes() {
    use seeddesk_locale::{presentation, Language, Preferences};
    let mut panel = panel(TestJobsTab::Definitions);
    let root_text = "Canonical root definition Save {count} /exact/Root Ö\u{301}";
    let external = "External app prose Save {count} /exact/App Ö\u{301}";
    let unknown = "Unknown root prose Save {count} /exact/Future Ö\u{301}";
    let catalog = panel.catalog.as_mut().unwrap().as_mut().unwrap();
    catalog.jobs[0].id = "fmt-seeddesk-mutator".into();
    catalog.jobs[0].description = root_text.into();
    catalog.jobs[1].id = "fmt-seeddesk-mutator".into();
    catalog.jobs[1].declared_in = Some("apps/external/TestJobDefinitions.json".into());
    catalog.jobs[1].description = external.into();
    catalog.jobs[2].description = unknown.into();
    let before = catalog.clone();
    let descriptions = |panel: &TestJobsPanel, width| {
        definitions_lines(panel, &test_font(), width)
            .into_iter()
            .filter_map(|line| {
                if let TestJobsLine::Description(text) = line {
                    Some(text)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
    };
    presentation::with_preferences(&Preferences::default(), || {
        let text = descriptions(&panel, 2000).join(" ");
        assert!(text.contains(root_text) && text.contains(external) && text.contains(unknown));
    });
    for width in [640, 1280] {
        presentation::with_preferences(
            &Preferences {
                language: Language::German,
                ..Preferences::default()
            },
            || {
                let text = descriptions(&panel, width).join(" ");
                assert!(text.contains(
                    "Prüft die Formatierung der Rust-Quellen von seeddesk-mutator mit rustfmt."
                ));
                assert!(!text.contains("Canonical root definition"));
                let catalog = panel.catalog.as_ref().unwrap().as_ref().unwrap();
                assert_eq!(
                    descriptions::display(&catalog.jobs[1]).as_bytes(),
                    external.as_bytes()
                );
                assert_eq!(
                    descriptions::display(&catalog.jobs[2]).as_bytes(),
                    unknown.as_bytes()
                );
                assert_eq!(catalog, &before);
            },
        );
        presentation::with_preferences(&Preferences::default(), || {
            let text = descriptions(&panel, width).join(" ");
            assert!(text.contains(root_text));
            assert_eq!(panel.catalog.as_ref().unwrap().as_ref().unwrap(), &before);
        });
    }
}
