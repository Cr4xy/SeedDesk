#![allow(dead_code, unused_imports)]
use super::*;
include!("style_gallery.rs");

fn load_office(flow: &mut Flow) {
    flow.settings.load(Snapshot {
        printers: vec![printer("Office")],
        ..Snapshot::default()
    });
}
#[track_caller]
fn office_flow() -> Flow {
    let mut flow = flow();
    load_office(&mut flow);
    flow
}
fn ctrl() -> smithay_client_toolkit::seat::keyboard::Modifiers {
    smithay_client_toolkit::seat::keyboard::Modifiers {
        ctrl: true,
        ..Default::default()
    }
}
fn document(lines: usize) -> Document {
    Document::text(
        "Unsaved résumé",
        (0..lines)
            .map(|i| format!("Line {i}: Grüß dich — Ελληνικά\n"))
            .collect::<String>(),
    )
}
#[track_caller]
fn flow() -> Flow {
    let doc = document(3);
    let pages = layout(&doc, PageSetup::default()).unwrap();
    Flow {
        preview: Some(pages.render(&doc, 0).unwrap()),
        page_count: pages.pages.len(),
        document: Some(Arc::new(document(3))),
        cache_directory: crate::homes::Home::Cache.app_directory("seeddesk-printing-tests"),
        text: Some(Text::new().unwrap()),
        preview_dirty: false,
        ..Flow::default()
    }
}
fn printer(name: &str) -> Printer {
    Printer {
        name: name.into(),
        identity: None,
        state: "Ready".into(),
        state_presentation: None,
        accepting: true,
        media: vec!["iso_a4_210x297mm".into(), "na_letter_8.5x11in".into()],
        sides: vec!["one-sided".into(), "two-sided-long-edge".into()],
        color: vec!["color".into(), "monochrome".into()],
        formats: vec!["application/pdf".into()],
        max_copies: 4,
        defaults: Options {
            media: "iso_a4_210x297mm".into(),
            sides: "one-sided".into(),
            color: "color".into(),
            copies: 1,
        },
    }
}
fn summary(name: &str) -> Printer {
    Printer {
        media: vec![],
        sides: vec![],
        color: vec![],
        formats: vec![],
        max_copies: 1,
        defaults: Options {
            copies: 1,
            ..Options::default()
        },
        ..printer(name)
    }
}

#[test]
fn dialog_commands_recheck_availability_and_follow_keyboard_focus() {
    use crate::commands::{Command, Shortcut, Table, PRINT_DIALOG_START};
    let mut flow = flow();
    let table = crate::commands::printing(
        Table::new([Command::new(1, "Edit", crate::icon::Common::New)
            .shortcut(Shortcut::named(keys::Key::Enter).ctrl())]),
        &flow,
    );
    assert!(!table.get(1).unwrap().enabled);
    assert!(!table.get(PRINT_DIALOG_START + 10).unwrap().enabled);
    let control_enter = crate::keys::KeyPress::read(
        0xff0d,
        None,
        seeddesk_ui::TextFieldModifiers {
            control: true,
            ..Default::default()
        },
    );
    assert_eq!(
        table.matching(&control_enter, 0xff0d).unwrap().action,
        PRINT_DIALOG_START + 10
    );
    assert_eq!(flow.window_command(PRINT_DIALOG_START + 10), Some(false));
    assert!(!flow.submitting);
    flow.focus = 3;
    let plain_enter = crate::keys::KeyPress::read(0xff0d, None, Default::default());
    assert_eq!(
        flow.commands()
            .matching(&plain_enter, 0xff0d)
            .unwrap()
            .action,
        PRINT_DIALOG_START + 3
    );
    assert!(flow
        .commands()
        .get(PRINT_DIALOG_START + 3)
        .unwrap()
        .shortcuts
        .contains(&Shortcut::named(keys::Key::Enter)));
    assert_eq!(flow.window_command(PRINT_DIALOG_START + 8), Some(true));
    assert!(!flow.active());
    assert_eq!(flow.window_command(1), None);
}

#[test]
fn text_paginates_without_losing_lines_and_changes_with_page_setup() {
    let doc = document(180);
    let portrait = layout(&doc, PageSetup::default()).unwrap();
    let lines: Vec<_> = portrait
        .pages
        .iter()
        .flatten()
        .filter_map(|m| {
            if let Mark::Text(_, s) = m {
                Some(s.as_str())
            } else {
                None
            }
        })
        .collect();
    for i in 0..180 {
        assert!(lines.iter().any(|s| s.starts_with(&format!("Line {i}:"))));
    }
    let landscape = layout(
        &doc,
        PageSetup {
            landscape: true,
            ..PageSetup::default()
        },
    )
    .unwrap();
    assert_eq!(
        (portrait.width, portrait.height),
        (landscape.height, landscape.width)
    );
    assert!(landscape.pages.len() > portrait.pages.len());
    assert!(layout(
        &doc,
        PageSetup {
            width_mm: f64::NAN,
            ..PageSetup::default()
        }
    )
    .is_err());
    assert!(layout(
        &doc,
        PageSetup {
            width_mm: 30.0,
            margin_mm: 20.0,
            ..PageSetup::default()
        }
    )
    .is_err());
}
#[test]
fn a_single_wide_picture_opens_across_the_page_until_the_person_chooses() {
    let picture = |width: i32, height: i32| {
        let pixels = vec![0xff20_4060; (width * height) as usize];
        Picture::new(width, height, pixels).unwrap()
    };
    let shown = |flow: &mut Flow, document: Document| {
        flow.open(document);
        let landscape = flow.settings.page.landscape;
        flow.dismiss();
        landscape
    };
    let mut flow = flow_with_spooler(Arc::new(ServiceDouble::default()));
    let wide = || Document::picture("Wide", picture(3, 2));
    assert!(shown(&mut flow, wide()));
    assert!(
        !shown(&mut flow, document(3)),
        "the picture's side does not stay for the text after it"
    );
    assert!(!shown(&mut flow, Document::picture("Tall", picture(2, 3))));
    assert!(!shown(
        &mut flow,
        Document::picture("Square", picture(2, 2))
    ));
    let mut captioned = wide();
    captioned.push(Content::Text("What it shows".into()));
    assert!(!shown(&mut flow, captioned), "more than one picture");

    flow.open(wide());
    flow.orient(0);
    flow.dismiss();
    assert!(!shown(&mut flow, wide()), "the person chose upright");
    flow.open(document(3));
    flow.orient(1);
    flow.dismiss();
    assert!(shown(&mut flow, document(3)), "and then on its side");
}

#[test]
fn pictures_keep_their_shape_and_flatten_transparency_on_white() {
    let doc = Document::picture("Picture", Picture::new(20, 10, vec![0; 200]).unwrap());
    let pages = layout(&doc, PageSetup::default()).unwrap();
    let Mark::Picture(area, _) = &pages.pages[0][0] else {
        panic!("image page");
    };
    assert!((area.width - area.height * 2).abs() <= 1);
    let preview = pages.render(&doc, 0).unwrap();
    assert_eq!(preview.pixel(area.x * 2 + 2, area.y * 2 + 2), 0xffffffff);
}
#[test]
fn wide_and_tall_tables_repeat_headers_and_identifying_column() {
    let mut rows = vec![(0..12).map(|i| format!("Heading {i}")).collect::<Vec<_>>()];
    rows.extend((0..100).map(|i| (0..12).map(|j| format!("cell {i},{j}")).collect()));
    let doc = Document {
        title: "Sheet".into(),
        content: vec![Content::Table(rows)],
    };
    let pages = layout(&doc, PageSetup::default()).unwrap();
    let labels: Vec<_> = pages
        .pages
        .iter()
        .flatten()
        .filter_map(|m| {
            if let Mark::Text(_, s) = m {
                Some(s)
            } else {
                None
            }
        })
        .collect();
    for i in 0..100 {
        for j in 0..12 {
            assert!(labels.iter().any(|s| *s == &format!("cell {i},{j}")));
        }
    }
    for page in &pages.pages {
        assert!(page
            .iter()
            .any(|m| matches!(m,Mark::Text(_,s) if s=="Heading 0")));
    }
}
#[test]
fn printer_defaults_copies_and_reported_options_are_respected() {
    let mut settings = Settings::default();
    settings.load(Snapshot {
        printers: vec![printer("First"), printer("Default")],
        default: Some("Default".into()),
        ..Snapshot::default()
    });
    assert_eq!(settings.printer().unwrap().name, "Default");
    assert!(settings.ready());
    settings.options.copies = 5;
    assert!(!settings.ready());
    settings.choose(0);
    assert_eq!(settings.options.copies, 1);
    settings.options.media = "made-up".into();
    assert!(!settings.ready());
    settings.choose(0);
    settings.printers[0].accepting = false;
    assert!(!settings.ready());
}
#[test]
fn dialog_uses_shared_controls_and_reports_their_real_sources() {
    let mut flow = office_flow();
    let mut pixels = vec![0; 800 * 600 * 4];
    flow.paint(&mut Canvas::new(&mut pixels, 800, 600, 1));
    crate::frame_png::keep(&pixels, 800, 600, 1);
    for index in SETTINGS.into_iter().chain(BUTTONS) {
        flow.focus = index;
        flow.reveal_focus();
        flow.paint(&mut Canvas::new(&mut pixels, 800, 600, 1));
        let (rect, label) = if let Some(button) = BUTTONS.iter().position(|id| *id == index) {
            (
                flow.placed.buttons[button],
                flow.answers()[button].label.to_owned(),
            )
        } else {
            let (row, label, _) = &flow.rows[index];
            let rect = if index == 3 {
                choice::segments(*row, 2)[0]
            } else if index == PAGES {
                flow.pages_areas().unwrap().0
            } else {
                flow.number_layout(index).map_or(*row, |p| p.content)
            };
            (
                rect.intersect(flow.settings_area),
                if index == 3 {
                    "Portrait".to_owned()
                } else {
                    label.clone()
                },
            )
        };
        assert!(
            rect.width > 4 && rect.height > 4,
            "control {index} is visible"
        );
        let (x, y) = (f64::from(rect.x + 2), f64::from(rect.y + 2));
        assert_eq!(flow.at(x, y), Some(index));
        let answer = flow.inspect(x, y).unwrap();
        let last = answer.nodes.last().unwrap();
        assert_eq!(last.label, label);
        assert!(last
            .sources
            .iter()
            .all(|source| source.file.contains("/printing/")
                || source.file.ends_with("/number_field.rs")
                || source.file.ends_with("/choice.rs")));
    }
    flow.activate(1, 1);
    assert_eq!(flow.settings.options.copies, 2);
    flow.activate(3, 1);
    assert!(flow.settings.page.landscape);
    flow.uncertain = true;
    flow.activate(10, 1);
    assert!(!flow.busy());
    // A submission with nothing left to withdraw is already with the service.
    flow.submitting = true;
    assert!(!flow.target_enabled(CANCEL));
    assert_eq!(flow.try_dismiss(), Dismissal::Waiting);
    assert!(flow.active());
    flow.submitting = false;
    assert_eq!(flow.try_dismiss(), Dismissal::Closed);
    assert!(!flow.active());
}
#[test]
fn pdf_has_exact_object_offsets_and_page_pixels() {
    let doc = Document::text("Document", "Hello, 世界");
    let expected = pdf(&doc, PageSetup::default(), &AtomicBool::new(false)).unwrap();
    let cache = crate::homes::Home::Cache
        .app_directory("seeddesk-printing-tests")
        .unwrap();
    let snapshot = document::pdf_snapshot(
        &doc,
        PageSetup::default(),
        &OutputOptions::default(),
        &AtomicBool::new(false),
        &cache,
    )
    .unwrap();
    let mut bytes = vec![0; snapshot.len() as usize];
    snapshot.read_at(&mut bytes, 0).unwrap();
    assert_eq!(bytes, expected);
    assert!(bytes.starts_with(b"%PDF-1.4\n"));
    assert!(bytes.ends_with(b"%%EOF\n"));
    let source = String::from_utf8_lossy(&bytes);
    let xref = source
        .rsplit("startxref\n")
        .next()
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert_eq!(&bytes[xref..xref + 4], b"xref");
    let cross_reference = std::str::from_utf8(&bytes[xref..]).unwrap();
    let entries = cross_reference.lines().skip(3).take(5);
    for (i, line) in entries.enumerate() {
        let offset = line[..10].parse::<usize>().unwrap();
        assert!(bytes[offset..].starts_with(format!("{} 0 obj", i + 1).as_bytes()));
    }
    let marker = b"/Filter /RunLengthDecode";
    let at = bytes
        .windows(marker.len())
        .position(|s| s == marker)
        .unwrap();
    let start = at
        + bytes[at..]
            .windows(7)
            .position(|s| s == b"stream\n")
            .unwrap()
        + 7;
    let mut rgb = Vec::new();
    let mut at = start;
    loop {
        let n = bytes[at];
        at += 1;
        match n {
            128 => break,
            0..=127 => {
                rgb.extend(&bytes[at..at + usize::from(n) + 1]);
                at += usize::from(n) + 1;
            }
            _ => {
                rgb.extend(std::iter::repeat_n(bytes[at], 257 - usize::from(n)));
                at += 1;
            }
        }
    }
    let expected = layout(&doc, PageSetup::default())
        .unwrap()
        .render(&doc, 0)
        .unwrap();
    let expected: Vec<_> = expected
        .pixels()
        .iter()
        .flat_map(|p| {
            [
                ((p >> 16) & 255) as u8,
                ((p >> 8) & 255) as u8,
                (p & 255) as u8,
            ]
        })
        .collect();
    assert_eq!(rgb, expected);
    assert!(pdf(&doc, PageSetup::default(), &AtomicBool::new(true)).is_err());
}

struct ServiceDouble {
    snapshot: Snapshot,
    details: BTreeMap<String, Result<Printer, Error>>,
    looked_up: std::sync::Mutex<Vec<String>>,
    cancel_after_lookup: Option<Arc<AtomicBool>>,
    result: Result<u32, Error>,
    on_submit: Option<Box<dyn Fn() -> Result<u32, Error> + Send + Sync>>,
    submitted: std::sync::Mutex<Vec<(Options, Vec<u8>)>>,
    submitted_titles: std::sync::Mutex<Vec<String>>,
}
impl Default for ServiceDouble {
    fn default() -> Self {
        Self {
            snapshot: Snapshot {
                printers: vec![summary("Office")],
                ..Snapshot::default()
            },
            details: BTreeMap::from([("Office".into(), Ok(printer("Office")))]),
            looked_up: Default::default(),
            cancel_after_lookup: None,
            result: Ok(42),
            on_submit: None,
            submitted: Default::default(),
            submitted_titles: Default::default(),
        }
    }
}
impl Spooler for ServiceDouble {
    fn printers(&self) -> Result<Snapshot, Error> {
        Ok(self.snapshot.clone())
    }
    fn printer(&self, name: &str) -> Result<Printer, Error> {
        self.looked_up.lock().unwrap().push(name.into());
        if let Some(cancel) = &self.cancel_after_lookup {
            cancel.store(true, Ordering::Release);
        }
        self.details.get(name).expect("queue details").clone()
    }
    fn submit(
        &self,
        _: &Printer,
        options: &Options,
        document: &DocumentSnapshot,
        _: &AtomicBool,
    ) -> Result<u32, Error> {
        self.submitted_titles
            .lock()
            .unwrap()
            .push(document.title().into());
        self.submitted.lock().unwrap().push((options.clone(), {
            let mut bytes = vec![0; document.len() as usize];
            document.read_at(&mut bytes, 0).unwrap();
            bytes
        }));
        if let Some(on_submit) = &self.on_submit {
            on_submit()
        } else {
            self.result.clone()
        }
    }
}
fn finish_worker(flow: &mut Flow) {
    if let Some(worker) = &mut flow.worker {
        worker.thread.take().unwrap().join().unwrap();
    }
    assert!(flow.poll());
}

fn ready_pdf_service(
    directory: &crate::test_support::Directory,
) -> crate::document::save_order::Service {
    let owner = crate::document::save_order::Owner::open(&directory.join("order")).unwrap();
    crate::document::save_order::Service::from_owner(owner)
}

fn flow_with_spooler(service: Arc<dyn Spooler>) -> Flow {
    let (pdf, script) = crate::document::save_order::Service::script_for_test();
    script.take_preparation().unwrap().finish(Err(
        "PDF startup is not part of this physical-print fixture.".into(),
    ));
    Flow::with_spooler(service).with_pdf_service(pdf)
}
#[test]
fn discovery_loads_queue_details_and_enables_print_for_a_pdf_printer() {
    let service = Arc::new(ServiceDouble {
        snapshot: Snapshot {
            printers: vec![summary("First"), summary("Office")],
            default: Some("Office".into()),
            ..Snapshot::default()
        },
        details: BTreeMap::from([
            ("First".into(), Ok(printer("First"))),
            ("Office".into(), Ok(printer("Office"))),
        ]),
        ..ServiceDouble::default()
    });
    let mut flow = flow_with_spooler(service.clone());
    flow.open(document(1));
    finish_worker(&mut flow);
    assert_eq!(*service.looked_up.lock().unwrap(), ["First", "Office"]);
    assert_eq!(flow.settings.printer(), Some(&printer("Office")));
    assert!(flow.settings.ready());
    assert!(flow.settings.problem().is_none());
    assert!(flow.target_enabled(PRINT));
    assert!(service.submitted.lock().unwrap().is_empty());
}
#[test]
fn failed_queue_details_keep_the_summary_visible_and_disable_only_that_queue() {
    let service = Arc::new(ServiceDouble {
        snapshot: Snapshot {
            printers: vec![summary("Office"), summary("Other")],
            default: Some("Office".into()),
            ..Snapshot::default()
        },
        details: BTreeMap::from([
            ("Office".into(), Err(Error::Unauthorized)),
            ("Other".into(), Ok(printer("Other"))),
        ]),
        ..ServiceDouble::default()
    });
    let mut flow = flow_with_spooler(service.clone());
    flow.open(document(1));
    finish_worker(&mut flow);
    assert_eq!(*service.looked_up.lock().unwrap(), ["Office", "Other"]);
    assert_eq!(
        flow.settings.printers,
        [summary("Office"), printer("Other")]
    );
    assert!(flow.labels()[0].0.contains("Office"));
    assert!(!flow.settings.ready());
    assert!(!flow.target_enabled(PRINT));
    let problem = flow.settings.problem().unwrap();
    assert!(problem.contains("Could not load this printer's paper sizes and print settings"));
    assert!(problem.contains("authorization"));
    flow.submit();
    assert!(!flow.busy());
    assert!(service.submitted.lock().unwrap().is_empty());

    flow.settings.choose(1);
    assert!(flow.settings.ready());
    assert!(flow.target_enabled(PRINT));
    assert!(flow.settings.problem().is_none());

    // A successful refresh replaces the failed queue's summary and clears
    // its previous problem, allowing it to print without reopening the dialog.
    flow.service = Service(Arc::new(ServiceDouble::default()));
    flow.refresh();
    finish_worker(&mut flow);
    assert_eq!(flow.settings.printer(), Some(&printer("Office")));
    assert!(flow.settings.ready());
    assert!(flow.settings.problem().is_none());
}
#[test]
fn cancellation_between_queues_stops_further_capability_requests() {
    let cancel = Arc::new(AtomicBool::new(false));
    let service = ServiceDouble {
        snapshot: Snapshot {
            printers: vec![summary("Office"), summary("Second"), summary("Third")],
            ..Snapshot::default()
        },
        cancel_after_lookup: Some(cancel.clone()),
        ..ServiceDouble::default()
    };
    assert!(matches!(discover(&service, &cancel), Err(Error::Cancelled)));
    assert_eq!(*service.looked_up.lock().unwrap(), ["Office"]);
}
#[test]
fn the_flow_freezes_content_and_sends_once_after_explicit_print() {
    let service = Arc::new(ServiceDouble::default());
    let mut flow = flow_with_spooler(service.clone());
    let mut doc = Document::text("Draft", "Unsaved original");
    flow.open(doc.clone());
    doc.content[0] = Content::Text("Later edits".into());
    finish_worker(&mut flow);
    flow.update_preview();
    finish_worker(&mut flow);
    assert!(service.submitted.lock().unwrap().is_empty());
    flow.activate(1, 1);
    flow.preview_dirty = false;
    flow.activate(10, 1);
    flow.activate(10, 1);
    finish_worker(&mut flow);
    assert!(flow.completed);
    assert_eq!(*service.submitted_titles.lock().unwrap(), ["Draft"]);
    let sent = service.submitted.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0.copies, 2);
    let expected = pdf(
        &Document::text("Draft", "Unsaved original"),
        PageSetup::default(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(sent[0].1, expected);
    drop(sent);
    flow.submit();
    assert!(!flow.busy());
}
#[test]
fn uncertain_submission_never_retries_and_can_be_closed() {
    let service = Arc::new(ServiceDouble {
        result: Err(Error::Uncertain),
        ..ServiceDouble::default()
    });
    let mut flow = flow_with_spooler(service.clone());
    flow.open(document(1));
    finish_worker(&mut flow);
    flow.preview_dirty = false;
    flow.submit();
    finish_worker(&mut flow);
    assert!(flow.uncertain);
    flow.submit();
    flow.activate(9, 1);
    assert!(!flow.busy());
    assert_eq!(service.submitted.lock().unwrap().len(), 1);
    flow.dismiss();
    assert!(!flow.active());
}

#[test]
fn text_layout_keeps_indentation_tabs_and_blank_lines() {
    let doc = Document::text("Source", "    alpha\n\tbeta\n\nend");
    let pages = layout(&doc, PageSetup::default()).unwrap();
    let lines: Vec<_> = pages
        .pages
        .iter()
        .flatten()
        .filter_map(|mark| {
            if let Mark::Text(_, line) = mark {
                Some(line.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(lines, ["    alpha", "    beta", "", "end"]);
}
#[test]
fn rich_blocks_keep_picture_position_quotes_and_links() {
    use crate::rich_text::{Block, Figure, Style};
    let rich = crate::rich_text::Document {
        blocks: vec![
            Block::line("Before", Style::Body),
            Block::line("", Style::Picture(0)),
            Block {
                quote: 1,
                ..Block::line("After", Style::Body)
            },
        ],
        figures: vec![Figure {
            alt: "Caption".into(),
            ..Default::default()
        }],
        links: vec!["https://example.test/story".into()],
        ..Default::default()
    };
    let picture = Picture::new(1, 1, vec![0xff00ff00]).unwrap();
    let mut doc = Document::text("Article", "Headline");
    doc.append_rich(&rich, |_| Some(&picture));
    assert!(matches!(&doc.content[1], Content::Text(s) if s == "Before\n"));
    assert!(matches!(&doc.content[2], Content::Picture(_)));
    assert!(
        matches!(&doc.content[3], Content::Text(s) if s.contains("Caption\n> After") && s.contains("https://example.test/story"))
    );
}
#[test]
fn small_dialog_scrolls_settings_and_stops_waking_when_closed() {
    let mut flow = office_flow();
    for scale in [1, 2] {
        let mut pixels = vec![0; (480 * 320 * scale * scale * 4) as usize];
        let mut canvas = Canvas::new(&mut pixels, 480 * scale, 320 * scale, scale);
        flow.paint(&mut canvas);
        assert!(flow.scrollbar.is_shown());
        flow.focus = 7;
        flow.reveal_focus();
        flow.paint(&mut canvas);
        assert!(flow.rows[7].0.intersect(flow.settings_area).height >= 24);
        crate::frame_png::keep(&pixels, 480 * scale, 320 * scale, scale);
    }
    flow.dismiss();
    assert!(flow.wait().is_none());
}

pub struct EditingHost {
    field: crate::field::Field,
    text: Text,
}
impl Host for EditingHost {
    fn text_field(&self) -> Option<View<'_>> {
        Some(View {
            field: &self.field,
            text: &self.text,
            area: Rect::new(0, 0, 200, 30),
            size: 12.0,
        })
    }
    fn text_field_mut(&mut self) -> Option<&mut crate::field::Field> {
        Some(&mut self.field)
    }
    fn focus_text_field_at(&mut self, _: f64, _: f64) -> bool {
        true
    }
}
#[test]
fn a_modal_print_dialog_blocks_typing_cut_and_async_paste_into_the_document() {
    let mut host = EditingHost {
        field: crate::field::Field::new("Unsaved"),
        text: Text::new().unwrap(),
    };
    host.field.select_all();
    let mut flow = flow();
    let mut fields: Fields<'_, &mut EditingHost> = Fields::Print(&mut flow);
    assert!(fields.text_field().is_none());
    assert!(fields.text_field_mut().is_none());
    assert!(!fields.focus_text_field_at(1.0, 1.0));
    assert!(fields.copy_field_text().is_none());
    assert!(!fields.insert_field_text("typed"));
    assert!(!fields.paste_field_text("late paste"));
    fields.select_cut();
    assert_eq!(host.field.text(), "Unsaved");
    flow.dismiss();
    let mut fields = Fields::App(&mut host);
    assert!(fields.paste_field_text("After closing"));
    assert_eq!(host.field.text(), "After closing");
}
struct Offline;
impl Spooler for Offline {
    fn printers(&self) -> Result<Snapshot, Error> {
        Err(Error::Unavailable)
    }
    fn printer(&self, _: &str) -> Result<Printer, Error> {
        panic!("an unavailable printing service must receive no queue lookup")
    }
    fn submit(
        &self,
        _: &Printer,
        _: &Options,
        _: &DocumentSnapshot,
        _: &AtomicBool,
    ) -> Result<u32, Error> {
        panic!("an unavailable printing service must receive no document")
    }
}
#[test]
fn discovery_failure_is_reported_and_can_be_closed_without_submitting() {
    let mut flow = flow_with_spooler(Arc::new(Offline));
    flow.open(document(1));
    finish_worker(&mut flow);
    assert!(flow.complaint.as_ref().unwrap().contains("unavailable"));
    assert!(!flow.settings.ready());
    flow.submit();
    assert!(!flow.busy());
    flow.dismiss();
    assert!(flow.wait().is_none());
}

pub fn pages_layout_controls_use_real_fields_and_invalid_ranges_block_submission<
    W: WindowDriver,
>() {
    use smithay_client_toolkit::seat::keyboard::Keysym;
    let directory = crate::test_support::Directory::new("print-layout-fields");
    let mut flow = flow().with_pdf_service(ready_pdf_service(&directory));
    let doc = document(220);
    let pages = layout(&doc, PageSetup::default()).unwrap();
    assert!(pages.pages.len() >= 4);
    flow.page_count = pages.pages.len();
    flow.preview = Some(pages.render(&doc, 0).unwrap());
    flow.document = Some(Arc::new(doc));
    load_office(&mut flow);
    flow.sync_numbers();
    let document = EditingHost {
        field: crate::field::Field::new("Unsaved document"),
        text: Text::new().unwrap(),
    };
    let mut window = W::open("print-layout-probe", 800, 700, flow, document);
    window.flow_mut().focus = PAGES;
    window.flow_mut().reveal_focus();
    window.repaint();
    let (_, content) = window.flow().pages_areas().unwrap();
    window.click_in(content).type_text("3-4,1,3");
    assert_eq!(
        window.flow().settings.output.selection,
        PageSelection::parse("1,3-4").unwrap()
    );
    window
        .press_key(keys::Key::Tab)
        .press_key(keys::Key::Right)
        .press_key(keys::Key::Tab)
        .chord(ctrl(), Keysym::a)
        .type_text("50")
        .press_key(keys::Key::Tab)
        .press_key(keys::Key::Space);
    let output = &window.flow().settings.output;
    assert_eq!(output.pages_per_sheet, 2);
    assert_eq!(output.scale_percent, 50.0);
    assert!(output.reverse);
    assert_eq!(
        output.pages(window.flow().page_count).collect::<Vec<_>>(),
        [3, 2, 0]
    );
    assert_eq!(window.document().field.text(), "Unsaved document");

    window.flow_mut().focus = PAGES;
    window.flow_mut().reveal_focus();
    window.repaint();
    let (_, content) = window.flow().pages_areas().unwrap();
    window
        .click_in(content)
        .chord(ctrl(), Keysym::a)
        .type_text("0");
    assert!(window.flow().pages_problem.is_some());
    assert!(!window.flow().target_enabled(PRINT));
    assert!(!window.flow().target_enabled(SAVE_PDF));
    window.chord(ctrl(), Keysym::Return);
    assert!(window.flow().submission_ticket().is_none());
    assert!(!window.flow().choosing_pdf());
    assert_eq!(
        window.flow().settings.output.selection,
        PageSelection::parse("1,3-4").unwrap()
    );
}

pub fn print_numbers_use_the_shell_fields_and_leave_the_document_alone<W: WindowDriver>() {
    use smithay_client_toolkit::seat::keyboard::Keysym;
    let mut flow = office_flow();
    flow.sync_numbers();
    let mut document = EditingHost {
        field: crate::field::Field::new("Unsaved document"),
        text: Text::new().unwrap(),
    };
    document.field.select_all();
    let mut window = W::open("print-window-probe", 800, 600, flow, document);
    let field = window.flow().number_layout(1).unwrap();
    window
        .click_in(field.content)
        .chord(ctrl(), Keysym::a)
        .type_text("3");
    window.chord(ctrl(), Keysym::a).chord(ctrl(), Keysym::c);
    assert_eq!(window.copied_text().as_deref(), Some("3"));
    window
        .put_text_on_clipboard("999 copies")
        .chord(ctrl(), Keysym::v)
        .settle_transfers();
    window.press_key(keys::Key::Tab);
    assert_eq!(
        window.flow().settings.options.copies,
        4,
        "the printer's reported maximum"
    );
    let down = window.flow().number_layout(1).unwrap().down;
    window.click_in(down);
    assert_eq!(
        window.flow().settings.options.copies,
        3,
        "one click steps once"
    );
    let margin = window.flow().number_layout(4).unwrap().content;
    window
        .click_in(margin)
        .chord(ctrl(), Keysym::a)
        .type_text("23");
    let enter = crate::keys::KeyPress::read(Keysym::Return.raw(), None, Default::default());
    assert_eq!(
        window
            .flow()
            .commands()
            .matching(&enter, Keysym::Return.raw())
            .unwrap()
            .action,
        crate::commands::PRINT_DIALOG_START + 128,
        "Enter commits the number through its table entry",
    );
    window.press_key(keys::Key::Enter);
    assert_eq!(window.flow().settings.page.margin_mm, 23.0);
    window
        .chord(ctrl(), Keysym::a)
        .type_text("49")
        .press_key(keys::Key::Escape);
    assert!(
        window.flow().active(),
        "Escape first gives the committed margin back"
    );
    assert_eq!(window.flow().numbers.margin.text(), "23");
    window.press_key(keys::Key::PageUp);
    assert_eq!(window.flow().settings.page.margin_mm, 28.0);
    assert_eq!(window.document().field.text(), "Unsaved document");
    let inventory = window.flow().inventory(128);
    let copies = inventory
        .nodes
        .iter()
        .find(|n| n.control_id.as_deref() == Some("print.copies"))
        .unwrap();
    assert_eq!(
        copies.value,
        Some(seeddesk_app_ui::inventory::Value::text(
            "3",
            Some(seeddesk_app_ui::inventory::TextSelection {
                anchor: 1,
                cursor: 1
            })
        ))
    );
    assert!(inventory
        .nodes
        .iter()
        .any(|n| n.label == number_field::UP_LABEL && n.interaction.supports_press));
    let orientation = choice::segments(window.flow().rows[3].0, 2);
    window.click_in(orientation[1]);
    assert!(window.flow().settings.page.landscape);
    window.click_in(orientation[1]);
    assert!(
        window.flow().settings.page.landscape,
        "choosing it again keeps it"
    );
    window.press_key(keys::Key::Home);
    assert!(!window.flow().settings.page.landscape);
    let cancel = window.flow().placed.buttons[0];
    window.click_in(cancel).type_text("After closing");
    assert!(!window.flow().active());
    assert_eq!(window.document().field.text(), "After closing");
}

pub fn a_press_started_on_disabled_print_stays_unarmed_when_preview_becomes_ready<
    W: WindowDriver,
>() {
    let mut flow = office_flow();
    flow.sync_numbers();
    flow.service = Service(Arc::new(ServiceDouble::default()));
    let (send, receiver) = mpsc::channel();
    flow.worker = Some(Worker {
        kind: Work::Preview,
        receiver,
        thread: None,
        cancel: Arc::new(AtomicBool::new(false)),
        admission: None,
        retired: false,
        answered: false,
    });
    let document = EditingHost {
        field: crate::field::Field::new("Document"),
        text: Text::new().unwrap(),
    };
    let mut window = W::open("disabled-print-press", 800, 600, flow, document);
    let print_button = BUTTONS.iter().position(|id| *id == PRINT).unwrap();
    let area = window.flow().placed.buttons[print_button];
    assert!(!window.flow().target_enabled(PRINT));
    assert_eq!(
        window.flow().at(
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        ),
        Some(PRINT)
    );
    window
        .move_to(
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        )
        .press(BTN_LEFT);
    assert_eq!(window.flow().pressed, None);
    send.send(Answer::Preview(Ok((
        Arc::new(
            document::PageIndex::build(
                window.flow().document.as_ref().unwrap(),
                PageSetup::default(),
                &|| false,
            )
            .unwrap(),
        ),
        window.flow().preview.clone().unwrap(),
    ))))
    .unwrap();
    assert!(window.flow_mut().poll());
    assert!(window.flow().target_enabled(PRINT));
    window.release(BTN_LEFT);
    assert!(!window.flow().submitting);
    window.click_in(area);
    assert!(window.flow().submitting, "a fresh enabled press submits");
}

#[test]
fn receiving_an_answer_does_not_join_a_worker_that_is_still_running() {
    let mut flow = flow();
    let (answered, received) = mpsc::channel();
    let (release, held) = mpsc::channel();
    flow.start(Work::Discovery, move |sender, _| {
        sender
            .send(Answer::Printers(Err(Error::Unavailable)))
            .unwrap();
        answered.send(()).unwrap();
        held.recv().unwrap();
    });
    received.recv().unwrap();
    assert!(flow.poll());
    assert!(flow.worker.as_ref().unwrap().answered);
    assert!(!flow
        .worker
        .as_ref()
        .unwrap()
        .thread
        .as_ref()
        .unwrap()
        .is_finished());
    flow.dismiss();
    assert!(!flow.active());
    assert!(flow.wait().is_some());
    release.send(()).unwrap();
    flow.worker
        .as_mut()
        .unwrap()
        .thread
        .take()
        .unwrap()
        .join()
        .unwrap();
    assert!(!flow.poll());
    assert!(flow.wait().is_none());
}
#[test]
fn dismiss_and_reopen_keep_one_worker_and_only_the_newest_pending_request() {
    let scratch = crate::test_support::Directory::new("printing-reopen-ready-pdf");
    let mut flow = flow().with_pdf_service(ready_pdf_service(&scratch));
    let (entered, started) = mpsc::channel();
    let (release, held) = mpsc::channel();
    flow.start(Work::Discovery, move |sender, _| {
        entered.send(()).unwrap();
        held.recv().unwrap();
        let _ = sender.send(Answer::Printers(Err(Error::Unauthorized)));
    });
    started.recv().unwrap();
    let old_cancel = flow.worker.as_ref().unwrap().cancel.clone();
    flow.dismiss();
    flow.open(Document::text("Second", "second"));
    let (latest, seen_latest) = mpsc::channel();
    let (discarded, seen_discarded) = mpsc::channel();
    flow.start(Work::Discovery, move |_, _| {
        let _ = discarded.send(());
    });
    flow.start(Work::Discovery, move |sender, _| {
        latest.send(()).unwrap();
        sender
            .send(Answer::Printers(Err(Error::Unsupported)))
            .unwrap();
    });
    assert!(old_cancel.load(Ordering::Acquire));
    assert!(matches!(
        seen_latest.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(matches!(
        seen_discarded.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert_eq!(flow.document.as_ref().unwrap().title, "Second");
    flow.preview_dirty = false;
    release.send(()).unwrap();
    flow.worker
        .as_mut()
        .unwrap()
        .thread
        .take()
        .unwrap()
        .join()
        .unwrap();
    assert!(!flow.poll());
    finish_worker(&mut flow);
    seen_latest.recv().unwrap();
    assert_eq!(flow.complaint, Some(Error::Unsupported.to_string()));
    assert!(flow.worker.is_none());
}
#[test]
fn dropping_the_flow_cancels_a_finite_worker_without_waiting_for_it() {
    let mut flow = flow();
    let (entered, started) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let (ended, finished) = mpsc::channel();
    flow.start(Work::Preview, move |_, cancel| {
        entered.send(cancel.clone()).unwrap();
        held.recv().unwrap();
        ended.send(cancel.load(Ordering::Acquire)).unwrap();
    });
    let cancel = started.recv().unwrap();
    drop(flow);
    assert!(cancel.load(Ordering::Acquire));
    release.send(()).unwrap();
    assert!(finished.recv().unwrap());
}
#[test]
fn large_text_has_no_byte_or_page_ceiling_and_tail_pages_are_reachable() {
    let mut body = "\r".repeat(8 * 1024 * 1024 + 1);
    body.push_str(&"\n".repeat(50_000));
    body.push_str("\nFinal Unicode résumé 世界");
    let doc = Document::text("Large draft", body);
    let pages = document::PageIndex::build(&doc, PageSetup::default(), &|| false).unwrap();
    assert!(pages.len() > 1000);
    let last = pages.page(&doc, pages.len() - 1, &|| false).unwrap();
    assert!(last.iter().any(
        |mark| matches!(mark, Mark::Text(_, line) if line.contains("Final Unicode résumé 世界"))
    ));
    assert!(pages.page(&doc, 0, &|| true).is_err());
}
#[test]
fn cancellation_is_checked_inside_a_long_wrapped_line() {
    let doc = Document::text("Cancelled", "x".repeat(100_000));
    let checks = std::cell::Cell::new(0);
    let abort = || {
        checks.set(checks.get() + 1);
        checks.get() >= 47
    };
    assert!(document::PageIndex::build(&doc, PageSetup::default(), &abort).is_err());
    assert!(checks.get() < 100);
}

#[test]
fn an_old_preview_completion_cannot_key_its_index_to_the_new_margins() {
    let mut flow = flow();
    let doc = Arc::new(document(150));
    flow.document = Some(doc.clone());
    let old_setup = flow.settings.page;
    let old = Arc::new(document::PageIndex::build(&doc, old_setup, &|| false).unwrap());
    let (sender, receiver) = mpsc::channel();
    flow.worker = Some(Worker {
        kind: Work::Preview,
        receiver,
        thread: None,
        cancel: Arc::new(AtomicBool::new(false)),
        admission: None,
        retired: false,
        answered: false,
    });
    flow.settings.page.margin_mm = 50.0;
    flow.preview_dirty = true;
    let new_setup = flow.settings.page;
    let expected = document::PageIndex::build(&doc, new_setup, &|| false).unwrap();
    assert_ne!(old.len(), expected.len());
    let picture = old.render(&doc, 0, &|| false).unwrap();
    sender.send(Answer::Preview(Ok((old, picture)))).unwrap();
    assert!(flow.poll());
    assert_eq!(flow.page_index.as_ref().unwrap().1.setup, old_setup);
    flow.update_preview();
    finish_worker(&mut flow);
    assert_eq!(flow.page_count, expected.len());
    let (key, cached) = flow.page_index.as_ref().unwrap();
    assert_eq!(*key, new_setup);
    assert_eq!(cached.setup, new_setup);
}

pub fn german_print_window_reflows_controls_live_and_preserves_the_document_snapshot<
    W: WindowDriver,
>() {
    use crate::regional::{self, Language, Preferences};
    use smithay_client_toolkit::seat::keyboard::Keysym;
    let english = Preferences {
        language: Language::English,
        ..Default::default()
    };
    let german = Preferences {
        language: Language::German,
        ..Default::default()
    };
    let mut printing = flow();
    printing.settings.load(Snapshot {
        printers: vec![Printer {
            state: "External Save {name} Grüße".into(),
            ..printer("External_Save-name")
        }],
        ..Default::default()
    });
    assert_eq!(printing.settings.printers.len(), 1);
    assert!(printing.settings.printer().unwrap().valid());
    printing.sync_numbers();
    printing.set_message(
        "Choose a printer and page setup. Tab moves between settings; arrows change them.",
        &[],
    );
    let snapshot = match &printing.document.as_ref().unwrap().content[0] {
        Content::Text(body) => body.as_bytes().to_vec(),
        _ => panic!("text snapshot"),
    };
    let draft = "Save {count}\nÜbernehmen 👩‍💻";
    let mut window = regional::with_preferences(&english, || {
        let mut field = crate::field::Field::default().with_multiline();
        field.set(draft);
        W::open(
            "localized-print-probe",
            900,
            680,
            printing,
            EditingHost {
                field,
                text: Text::new().unwrap(),
            },
        )
    });
    let before = window.pixels();
    regional::with_preferences(&german, || {
        window.regional_changed(true).repaint();
        let labels = window.flow().labels();
        assert_eq!(labels[0].0, "Drucker: External_Save-name");
        assert_eq!(
            printer_state(window.flow().settings.printer().unwrap()),
            "External Save {name} Grüße"
        );
        assert!(labels[3].0.contains("Hochformat"));
        assert_eq!(window.flow().answers()[0].label, "Abbrechen");
        for (rect, button) in window
            .flow()
            .placed
            .buttons
            .iter()
            .zip(window.flow().answers())
        {
            assert!(
                rect.width
                    >= window
                        .flow()
                        .text
                        .as_ref()
                        .unwrap()
                        .measure(button.label, theme::text_size())
            );
        }
        let number = window.flow().number_layout(1).unwrap();
        window
            .click_in(number.content)
            .chord(ctrl(), Keysym::a)
            .type_text("3")
            .press_key(crate::keys::Key::Enter);
        assert_eq!(window.flow().settings.options.copies, 3);
    });
    assert_ne!(before, window.pixels());
    assert_eq!(window.document().field.text().as_bytes(), draft.as_bytes());
    assert!(
        matches!(&window.flow().document.as_ref().unwrap().content[0],Content::Text(body) if body.as_bytes()==snapshot)
    );
    regional::with_preferences(&english, || {
        window.regional_changed(true).repaint();
    });
    assert_eq!(window.flow().labels()[0].0, "Printer: External_Save-name");
    assert_eq!(
        printer_state(window.flow().settings.printer().unwrap()),
        "External Save {name} Grüße"
    );
}

#[test]
fn print_worker_owned_failure_rewords_live_without_changing_snapshot_or_outcome() {
    use crate::regional::{self, Language, Preferences};
    let english = Preferences {
        language: Language::English,
        ..Default::default()
    };
    let german = Preferences {
        language: Language::German,
        ..Default::default()
    };
    let mut flow = flow();
    let snapshot = flow.document.clone().unwrap();
    let options = flow.settings.options.clone();
    let (sender, receiver) = mpsc::channel();
    flow.worker = Some(Worker {
        kind: Work::Submission,
        receiver,
        thread: None,
        cancel: Arc::new(AtomicBool::new(false)),
        admission: None,
        retired: false,
        answered: false,
    });
    flow.submitting = true;
    let detail = "external {name} Grüße reason\n".repeat(1000);
    let message =
        crate::document::SaveError::Detail(error_message(&Error::Uncertain), detail.clone());
    sender.send(Answer::Submitted(Err(message), true)).unwrap();
    regional::with_preferences(&english, || assert!(flow.poll()));
    let before = flow.complaint.clone().unwrap();
    regional::with_preferences(&german, || assert!(flow.refresh_language()));
    assert_ne!(flow.complaint.as_ref().unwrap(), &before);
    assert!(flow.complaint.as_ref().unwrap().ends_with(&detail));
    assert!(flow.uncertain);
    assert!(!flow.submitting);
    assert!(!flow.completed);
    assert!(Arc::ptr_eq(&snapshot, flow.document.as_ref().unwrap()));
    assert_eq!(flow.settings.options, options);
}

#[test]
fn submission_tickets_and_final_receipts_survive_dialog_close_and_reopen() {
    let service = Arc::new(ServiceDouble::default());
    let mut flow = flow_with_spooler(service);
    assert_eq!(flow.submission_ticket(), None);
    flow.open(document(1));
    finish_worker(&mut flow);
    flow.preview_dirty = false;
    assert!(matches!(flow.pdf_status(), PdfStatus::Unavailable(_)));
    assert!(
        !flow.can_save_pdf(),
        "PDF startup does not gate physical Print"
    );
    assert_eq!(
        flow.submission_ticket(),
        None,
        "discovery does not admit a print"
    );
    flow.submit();
    let first = flow.submission_pending().unwrap();
    assert!(
        flow.finish_preparation_for_test(),
        "the service has the job"
    );
    assert_eq!(flow.try_dismiss(), Dismissal::Waiting);
    assert!(
        flow.active(),
        "an admitted print retains its final result owner"
    );
    finish_worker(&mut flow);
    assert_eq!(flow.submission_pending(), None);
    let receipt = flow.submission_receipt().unwrap();
    assert_eq!(receipt.ticket, first);
    assert!(
        matches!(&receipt.outcome, SubmissionOutcome::Accepted { destination, id: 42 } if destination == "Office")
    );
    flow.dismiss();
    assert_eq!(flow.submission_receipt().unwrap().ticket, first);
    flow.open(Document::text("New document", "New content"));
    finish_worker(&mut flow);
    flow.preview_dirty = false;
    assert_eq!(flow.submission_ticket(), Some(first));
    flow.service = Service(Arc::new(ServiceDouble {
        result: Err(Error::Uncertain),
        ..ServiceDouble::default()
    }));
    flow.submit();
    let second = flow.submission_pending().unwrap();
    assert_ne!(second, first);
    assert!(flow.submission_receipt().is_none());
    finish_worker(&mut flow);
    assert!(matches!(
        &flow.submission_receipt().unwrap().outcome,
        SubmissionOutcome::Failed {
            uncertain: true,
            ..
        }
    ));
    flow.dismiss();
    assert_eq!(flow.submission_receipt().unwrap().ticket, second);
}

#[test]
fn pdf_startup_is_lazy_and_never_replays_actions_after_a_controlled_retry() {
    use crate::document::save_order::{Owner, Service};
    use crate::file_question::{stand_in, Answer as FileAnswer, Asked};

    assert!(Flow::default().pdf_service.is_none());
    assert!(Flow::for_app("printing-lazy-pdf").pdf_service.is_none());
    let scratch = crate::test_support::Directory::new("printing-pdf-startup");
    let destination = scratch.join("must-not-replay.pdf");
    let questions = std::rc::Rc::new(std::cell::Cell::new(0));
    let asked = questions.clone();
    let _answering = stand_in::answering(move |_| {
        asked.set(asked.get() + 1);
        None
    });
    let (service, script) = Service::script_for_test();
    let first = script.take_preparation().unwrap();
    let mut flow = flow().with_pdf_service(service);

    assert_eq!(flow.pdf_status(), PdfStatus::Preparing);
    assert_eq!(flow.wait(), Some(Asked::POLL));
    assert!(!flow.retry_pdf());
    assert!(script.take_preparation().is_none());
    flow.save_pdf(destination.clone());
    assert!(!flow.choose_pdf());
    assert!(!flow.can_save_pdf());
    assert!(!flow.choosing_pdf());
    assert_eq!(questions.get(), 0);
    assert_eq!(flow.pdf_request_serial, 0);
    assert!(flow.pending_pdf_request.is_none());
    assert!(flow.submission_ticket().is_none());
    assert!(flow.pending.is_none());
    assert!(flow.worker.is_none());

    first.finish(Err("The state directory is unavailable.".into()));
    assert!(flow.poll(), "startup completion requests a repaint");
    assert_eq!(
        flow.pdf_status(),
        PdfStatus::Unavailable("The state directory is unavailable.".into())
    );
    assert_eq!(flow.wait(), None);
    flow.save_pdf(destination.clone());
    assert!(!flow.choose_pdf());
    assert!(!flow.poll(), "reading a failed status never retries it");
    assert!(script.take_preparation().is_none());
    assert_eq!(questions.get(), 0);
    assert_eq!(flow.pdf_request_serial, 0);
    assert!(flow.submission_ticket().is_none());

    assert!(flow.retry_pdf());
    let retry = script.take_preparation().unwrap();
    assert_eq!(flow.pdf_status(), PdfStatus::Preparing);
    assert!(!flow.retry_pdf(), "one initializer at a time");
    assert!(script.take_preparation().is_none());
    retry.finish(Ok(Owner::open(&scratch.join("order")).unwrap()));
    assert!(flow.poll());
    assert_eq!(flow.pdf_status(), PdfStatus::Ready);
    assert_eq!(flow.wait(), None);
    assert!(flow.can_save_pdf());
    assert!(!flow.retry_pdf());
    assert!(script.take_preparation().is_none());
    assert_eq!(questions.get(), 0, "old chooser requests are not replayed");
    assert_eq!(flow.pdf_request_serial, 0);
    assert!(flow.pending_pdf_request.is_none());
    assert!(flow.submission_ticket().is_none());
    assert!(flow.pending.is_none());
    assert!(flow.worker.is_none());
    assert!(!destination.exists(), "old path saves are not replayed");

    assert!(
        flow.choose_pdf(),
        "only a fresh action may ask where to save"
    );
    assert_eq!(questions.get(), 1);
    assert!(stand_in::answer_waiting(FileAnswer::Cancelled));
    assert!(flow.poll());
    assert!(flow.submission_ticket().is_none());
}

#[test]
fn page_ranges_n_up_reverse_and_scale_reach_pdf_output() {
    let doc = document(8);
    let setup = PageSetup {
        width_mm: 40.0,
        height_mm: 40.0,
        margin_mm: 5.0,
        ..PageSetup::default()
    };
    let original = pdf(&doc, setup, &AtomicBool::new(false)).unwrap();
    fn images(bytes: &[u8]) -> Vec<Vec<u8>> {
        let marker = b"/Filter /RunLengthDecode";
        let mut images = Vec::new();
        let mut at = 0;
        while let Some(next) = bytes[at..].windows(marker.len()).position(|v| v == marker) {
            at += next + marker.len();
            let header_end = bytes[at..]
                .windows(8)
                .position(|v| v == b"\nstream\n")
                .unwrap();
            let header = std::str::from_utf8(&bytes[at..at + header_end]).unwrap();
            let length = header
                .split("/Length ")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap();
            at += header_end + 8;
            images.push(bytes[at..at + length].to_vec());
            at += length;
        }
        images
    }
    let all_images = images(&original);
    assert!(all_images.len() >= 4);
    let mut options = OutputOptions {
        selection: PageSelection::parse("3-4, 1, 3").unwrap(),
        reverse: true,
        pages_per_sheet: 2,
        scale_percent: 80.0,
        ..OutputOptions::default()
    };
    assert_eq!(
        options.pages(all_images.len()).collect::<Vec<_>>(),
        [3, 2, 0]
    );
    let bytes = pdf_with_options(&doc, setup, &options, &AtomicBool::new(false)).unwrap();
    assert_eq!(
        images(&bytes),
        [
            all_images[3].clone(),
            all_images[2].clone(),
            all_images[0].clone()
        ]
    );
    assert!(bytes.windows(b"/Count 2".len()).any(|v| v == b"/Count 2"));
    assert!(bytes.windows(b" re W n ".len()).any(|v| v == b" re W n "));
    let xref_marker = b"startxref\n";
    let at = bytes
        .windows(xref_marker.len())
        .position(|v| v == xref_marker)
        .unwrap()
        + xref_marker.len();
    let xref = std::str::from_utf8(&bytes[at..])
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let entries = std::str::from_utf8(&bytes[xref..]).unwrap();
    for (index, entry) in entries
        .lines()
        .skip(3)
        .take_while(|line| line.len() == 19)
        .enumerate()
    {
        let offset = entry[..10].parse::<usize>().unwrap();
        assert!(bytes[offset..].starts_with(format!("{} 0 obj", index + 1).as_bytes()));
    }
    options.selection = PageSelection::parse("999-1000").unwrap();
    assert!(pdf_with_options(&doc, setup, &options, &AtomicBool::new(false)).is_err());
    for invalid in ["0", "3-1", "1,,2", "one"] {
        assert!(PageSelection::parse(invalid).is_err());
    }
}

#[test]
fn pdf_save_needs_no_printer_and_cancelled_output_preserves_the_destination() {
    use crate::file_question::{stand_in, Answer as FileAnswer};
    let _answering = stand_in::answering(|_| None);
    let scratch = crate::test_support::Directory::new("printing-pdf-no-printer");
    let mut flow = flow().with_pdf_service(ready_pdf_service(&scratch));
    let destination = flow
        .cache_directory
        .as_ref()
        .unwrap()
        .join("selected-pages.pdf");
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&destination, b"previous file").unwrap();
    assert!(write_pdf(
        &document(1),
        PageSetup::default(),
        &OutputOptions::default(),
        &AtomicBool::new(true),
        &destination
    )
    .is_err());
    assert_eq!(std::fs::read(&destination).unwrap(), b"previous file");
    assert!(flow.settings.printers.is_empty());
    let (release, held) = mpsc::channel();
    flow.start(Work::Discovery, move |sender, _| {
        held.recv().unwrap();
        let _ = sender.send(Answer::Printers(Err(Error::Unavailable)));
    });
    assert!(
        flow.can_save_pdf(),
        "printer discovery does not disable PDF output"
    );
    assert!(flow.choose_pdf());
    assert!(
        flow.submission_pending().is_none(),
        "choosing admits no save"
    );
    assert!(stand_in::answer_waiting(FileAnswer::Files {
        files: vec![destination.clone()],
        replace: vec![destination.clone()],
        filter: 0,
    }));
    assert!(flow.poll());
    let ticket = flow.submission_pending().unwrap();
    release.send(()).unwrap();
    flow.worker
        .as_mut()
        .unwrap()
        .thread
        .take()
        .unwrap()
        .join()
        .unwrap();
    flow.poll(); // retire discovery and start the one pending export
    finish_worker(&mut flow);
    assert!(std::fs::read(&destination).unwrap().starts_with(b"%PDF-"));
    assert!(
        matches!(&flow.submission_receipt().unwrap().outcome, SubmissionOutcome::SavedPdf { path } if path == &destination)
    );
    assert_eq!(flow.submission_receipt().unwrap().ticket, ticket);
    std::fs::remove_file(destination).unwrap();
}

/// Save as PDF publishes exactly where it was admitted, as a document save
/// does: a free name is only created, and the person's own link writes the
/// file it names and stays a link.
#[test]
fn save_as_pdf_creates_a_free_name_only_and_writes_through_the_persons_own_link() {
    use crate::file_question::{stand_in, Answer as FileAnswer};
    let _answering = stand_in::answering(|_| None);
    let scratch = crate::test_support::Directory::new("printing-pdf-exact");
    let mut flow = flow().with_pdf_service(ready_pdf_service(&scratch));
    let free = scratch.join("pages.pdf");
    assert!(flow.choose_pdf());
    // Something appears there after File Explorer found the name free.
    scratch.write("pages.pdf", b"theirs");
    assert!(stand_in::answer_waiting(FileAnswer::Files {
        files: vec![free.clone()],
        replace: Vec::new(),
        filter: 0,
    }));
    assert!(flow.poll());
    finish_worker(&mut flow);
    assert_eq!(std::fs::read(&free).unwrap(), b"theirs");
    match &flow.submission_receipt().unwrap().outcome {
        SubmissionOutcome::Failed { error, .. } => assert_eq!(
            error.render().unwrap(),
            crate::localization::format("save.name_taken", &[("name", "pages.pdf")])
        ),
        outcome => panic!("the PDF replaced what appeared: {outcome:?}"),
    }

    let real = scratch.join("real.pdf");
    scratch.write("real.pdf", b"old");
    let link = scratch.join("link.pdf");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(flow.choose_pdf());
    assert!(stand_in::answer_waiting(FileAnswer::Files {
        files: vec![link.clone()],
        replace: vec![link.clone()],
        filter: 0,
    }));
    assert!(flow.poll());
    finish_worker(&mut flow);
    assert!(std::fs::read(&real).unwrap().starts_with(b"%PDF-"));
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
}

#[test]
fn a_late_pdf_chooser_cannot_save_a_replacement_dialog_or_supersede_newer_work() {
    let scratch = crate::test_support::Directory::new("printing-pdf-stale");
    let mut flow = flow().with_pdf_service(ready_pdf_service(&scratch));
    flow.service = Service(Arc::new(ServiceDouble::default()));
    let stale = flow.prepare_pdf().unwrap();
    flow.dismiss();
    flow.open(Document::text("Replacement", "replacement content"));
    finish_worker(&mut flow);
    flow.preview_dirty = false;
    flow.save_pdf_request(stale, std::path::PathBuf::from("must-not-write.pdf"));
    assert!(flow.submission_ticket().is_none());
    let old = flow.prepare_pdf().unwrap();
    let current = flow.prepare_pdf().unwrap();
    flow.save_pdf_request(old, std::path::PathBuf::from("must-not-write.pdf"));
    assert!(flow.submission_ticket().is_none());
    flow.admit_submission(Some("Office".into()));
    let ticket = flow.submission_pending().unwrap();
    flow.save_pdf_request(current, std::path::PathBuf::from("must-not-write.pdf"));
    assert_eq!(flow.submission_pending(), Some(ticket));
    assert!(flow.worker.is_none());
}

#[test]
fn the_pdf_question_uses_the_native_save_contract_and_only_one_current_ask() {
    use crate::file_question::{stand_in, Answer as FileAnswer, Asked, Purpose};
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let asked = calls.clone();
    let _answering = stand_in::answering(move |question| {
        asked.set(asked.get() + 1);
        assert_eq!(question.purpose(), Purpose::Save);
        assert!(!question.takes_several());
        assert_eq!(question.folder(), None, "the desktop opens the home folder");
        assert_eq!(question.heading(), crate::localization::text("Save as PDF"));
        assert_eq!(question.verb(), crate::localization::text("Save"));
        assert_eq!(question.name(), "Q1_2026_ résumé_.pdf");
        assert_eq!(question.filters().len(), 1);
        assert!(question.filters()[0].offers_name("page.PDF"));
        assert!(!question.filters()[0].offers_name("page.txt"));
        assert!(question.places().is_empty());
        None
    });
    let scratch = crate::test_support::Directory::new("printing-pdf-native-question");
    let mut flow = Flow {
        document: Some(Arc::new(Document::text(" Q1/2026\\ résumé\n ", "draft"))),
        ..Flow::default()
    }
    .with_pdf_service(ready_pdf_service(&scratch));
    assert!(flow.choose_pdf());
    assert!(flow.choosing_pdf());
    assert!(!flow.can_save_pdf());
    assert!(!flow.choose_pdf());
    assert_eq!(calls.get(), 1);
    assert!(!flow.busy(), "the question owns no printing worker");
    assert_eq!(flow.wait(), Some(Asked::POLL));
    assert!(!flow.poll(), "the person is still choosing");
    assert!(stand_in::answer_waiting(FileAnswer::Cancelled));
    assert!(flow.poll());
    assert!(!flow.choosing_pdf());
    assert!(flow.can_save_pdf());
    assert_eq!(flow.wait(), None);
    assert!(flow.pending_pdf_request.is_none());
    assert!(flow.submission_ticket().is_none());
}

#[test]
fn pdf_question_names_are_valid_even_when_the_document_title_is_not_a_filename() {
    use crate::file_question::{stand_in, Answer as FileAnswer};
    let _answering = stand_in::answering(|question| {
        assert!(crate::files::invalid_name_reason(question.name()).is_none());
        assert!(question.name().ends_with(".pdf"));
        Some(FileAnswer::Cancelled)
    });
    let scratch = crate::test_support::Directory::new("printing-pdf-names");
    let service = ready_pdf_service(&scratch);
    for title in [
        "".to_owned(),
        ".".into(),
        "..".into(),
        "a".repeat(256),
        "\0/".into(),
    ] {
        let mut flow = Flow {
            document: Some(Arc::new(Document::text(title, "draft"))),
            ..Flow::default()
        }
        .with_pdf_service(service.clone());
        assert!(flow.choose_pdf());
        assert!(flow.poll());
        assert!(flow.can_save_pdf());
    }
}

#[test]
fn the_pdf_question_saves_its_frozen_content_and_options_after_overwrite_confirmation() {
    use crate::file_question::{stand_in, Answer as FileAnswer};
    let _answering = stand_in::answering(|_| None);
    let scratch = crate::test_support::Directory::new("printing-pdf-frozen");
    let mut flow = flow().with_pdf_service(ready_pdf_service(&scratch));
    flow.settings.page = PageSetup {
        width_mm: 40.0,
        height_mm: 40.0,
        margin_mm: 5.0,
        ..PageSetup::default()
    };
    flow.settings.output = OutputOptions {
        scale_percent: 80.0,
        pages_per_sheet: 2,
        selection: PageSelection::parse("1").unwrap(),
        ..OutputOptions::default()
    };
    let expected = pdf_with_options(
        flow.document.as_ref().unwrap(),
        flow.settings.page,
        &flow.settings.output,
        &AtomicBool::new(false),
    )
    .unwrap();
    let destination = flow
        .cache_directory
        .as_ref()
        .unwrap()
        .join("chooser-frozen.pdf");
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&destination, b"old file").unwrap();
    assert!(flow.choose_pdf());
    assert!(flow.submission_ticket().is_none());
    flow.document = Some(Arc::new(Document::text("Later title", "later draft")));
    flow.settings.page = PageSetup::default();
    flow.settings.output = OutputOptions::default();
    assert!(stand_in::answer_waiting(FileAnswer::Files {
        files: vec![destination.clone()],
        replace: vec![destination.clone()],
        filter: 0,
    }));
    assert!(flow.poll());
    let ticket = flow.submission_pending().unwrap();
    assert!(!flow.choosing_pdf());
    assert!(flow.pending_pdf_request.is_none());
    finish_worker(&mut flow);
    assert_eq!(std::fs::read(&destination).unwrap(), expected);
    let receipt = flow.submission_receipt().unwrap();
    assert_eq!(receipt.ticket, ticket);
    assert!(
        matches!(&receipt.outcome, SubmissionOutcome::SavedPdf { path } if path == &destination)
    );
    std::fs::remove_file(destination).unwrap();
}

#[test]
fn an_unavailable_pdf_question_keeps_the_snapshot_and_can_be_retried() {
    use crate::file_question::{stand_in, Answer as FileAnswer};
    let _answering = stand_in::answering(|_| None);
    let scratch = crate::test_support::Directory::new("printing-pdf-unavailable");
    let mut flow = flow().with_pdf_service(ready_pdf_service(&scratch));
    let snapshot = flow.document.clone().unwrap();
    assert!(flow.choose_pdf());
    assert!(stand_in::answer_waiting(FileAnswer::Unavailable(
        "The chooser is unavailable. Try again.".into()
    )));
    assert!(flow.poll());
    assert_eq!(
        flow.complaint.as_deref(),
        Some("The chooser is unavailable. Try again.")
    );
    assert!(Arc::ptr_eq(&snapshot, flow.document.as_ref().unwrap()));
    assert!(flow.submission_ticket().is_none());
    assert!(flow.pending_pdf_request.is_none());
    assert!(flow.can_save_pdf());
    assert!(flow.choose_pdf());
    flow.dismiss();
    assert!(!stand_in::answer_waiting(FileAnswer::Cancelled));
}

#[test]
fn dismissed_pdf_questions_and_newer_prints_withdraw_even_ready_chooser_answers() {
    use crate::file_question::{stand_in, Answer as FileAnswer};
    let _answering = stand_in::answering(|_| None);
    let scratch = crate::test_support::Directory::new("printing-pdf-withdraw");
    let mut flow = flow().with_pdf_service(ready_pdf_service(&scratch));
    flow.service = Service(Arc::new(ServiceDouble::default()));
    let destination = flow
        .cache_directory
        .as_ref()
        .unwrap()
        .join("must-not-save.pdf");
    assert!(flow.choose_pdf());
    assert!(stand_in::answer_waiting(FileAnswer::Files {
        files: vec![destination.clone()],
        replace: vec![],
        filter: 0,
    }));
    flow.dismiss();
    assert!(!flow.choosing_pdf());
    assert!(!flow.poll());
    assert!(flow.submission_ticket().is_none());
    flow.open(Document::text("Replacement", "replacement content"));
    finish_worker(&mut flow);
    flow.preview_dirty = false;
    assert!(flow.choose_pdf());
    assert!(stand_in::answer_waiting(FileAnswer::Files {
        files: vec![destination.clone()],
        replace: vec![],
        filter: 0,
    }));
    flow.submit();
    let ticket = flow.submission_pending().unwrap();
    assert!(!flow.choosing_pdf());
    finish_worker(&mut flow);
    assert_eq!(flow.submission_receipt().unwrap().ticket, ticket);
    assert!(matches!(
        &flow.submission_receipt().unwrap().outcome,
        SubmissionOutcome::Accepted { .. }
    ));
    assert!(!destination.exists());
    assert!(!stand_in::answer_waiting(FileAnswer::Cancelled));
}

#[test]
fn an_older_pdf_save_admitted_late_cannot_replace_a_newer_export_through_an_alias() {
    use crate::file_question::{stand_in, Answer as FileAnswer};
    let _answering = stand_in::answering(|_| None);
    let scratch = crate::test_support::Directory::new("printing-pdf-ordered-alias");
    let service = ready_pdf_service(&scratch);
    let real = scratch.join("real");
    std::fs::create_dir(&real).unwrap();
    let alias = scratch.join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let destination = real.join("export.pdf");
    let mut older = flow().with_pdf_service(service.clone());
    let mut newer = flow().with_pdf_service(service);
    newer.document = Some(Arc::new(Document::text("Newer", "newer PDF content")));
    let expected = pdf_with_options(
        newer.document.as_ref().unwrap(),
        newer.settings.page,
        &newer.settings.output,
        &AtomicBool::new(false),
    )
    .unwrap();

    // Hold the first worker before destination resolution, without moving its
    // actual Save action to after the newer action or depending on scheduling.
    let (release, held) = mpsc::channel();
    older.start(Work::Discovery, move |sender, _| {
        held.recv().unwrap();
        let _ = sender.send(Answer::Printers(Err(Error::Unavailable)));
    });
    assert!(older.choose_pdf());
    assert!(stand_in::answer_waiting(FileAnswer::Files {
        files: vec![destination.clone()],
        replace: vec![],
        filter: 0,
    }));
    assert!(older.poll());
    let old_ticket = older.submission_pending().unwrap();
    assert!(older.pending.is_some());

    assert!(newer.choose_pdf());
    assert!(stand_in::answer_waiting(FileAnswer::Files {
        files: vec![alias.join("export.pdf")],
        replace: vec![],
        filter: 0,
    }));
    assert!(newer.poll());
    finish_worker(&mut newer);
    assert!(matches!(
        &newer.submission_receipt().unwrap().outcome,
        SubmissionOutcome::SavedPdf { .. }
    ));
    assert_eq!(std::fs::read(&destination).unwrap(), expected);

    release.send(()).unwrap();
    older
        .worker
        .as_mut()
        .unwrap()
        .thread
        .take()
        .unwrap()
        .join()
        .unwrap();
    older.poll(); // retire discovery and dispatch the older admitted export
    finish_worker(&mut older);
    let receipt = older.submission_receipt().unwrap();
    assert_eq!(receipt.ticket, old_ticket);
    assert!(
        matches!(&receipt.outcome, SubmissionOutcome::SupersededPdf { path } if path == &destination)
    );
    assert_eq!(std::fs::read(&destination).unwrap(), expected);
    assert!(!older.submitting);
    assert!(older.completed);
    assert!(older.complaint.is_none());
    older.dismiss();
    assert_eq!(older.submission_receipt().unwrap().ticket, old_ticket);
}

fn hold_at(stage: Stage) -> (Hold, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached, at) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let hold: Hold = Arc::new(move |now| {
        if now == stage {
            let _ = reached.send(());
            let _ = held.lock().unwrap().recv();
        }
    });
    (hold, at, release)
}
fn drain(flow: &mut Flow) {
    while flow.worker.is_some() || flow.pending.is_some() {
        if let Some(thread) = flow.worker.as_mut().and_then(|w| w.thread.take()) {
            thread.join().unwrap();
        }
        flow.poll();
    }
}
fn ready_to_print(service: Arc<dyn Spooler>, title: &str) -> Flow {
    let mut flow = flow_with_spooler(service);
    flow.open(Document::text(title, "Unsaved text"));
    drain(&mut flow);
    flow.preview_dirty = false;
    assert!(flow.target_enabled(PRINT));
    flow
}
fn withdrawn(flow: &Flow, ticket: SubmissionTicket) -> bool {
    let receipt = flow.submission_receipt().unwrap();
    receipt.ticket == ticket
        && matches!(
            &receipt.outcome,
            SubmissionOutcome::Failed { error, uncertain: false }
                if *error == crate::document::SaveError::Owned(error_message(&Error::Cancelled))
        )
}

#[test]
fn cancel_withdraws_a_print_still_being_prepared_without_calling_the_service() {
    // Cancel or Escape while pages are laid out, and after the PDF is ready
    // but before the service is called: both withdraw the Print.
    for stage in [Stage::Preparing, Stage::Prepared] {
        let service = Arc::new(ServiceDouble::default());
        let mut flow = ready_to_print(service.clone(), "Draft");
        let (hold, reached, release) = hold_at(stage);
        flow.hold = Some(hold);
        flow.submit();
        let ticket = flow.submission_pending().unwrap();
        reached.recv().unwrap();
        assert!(flow.target_enabled(CANCEL), "{stage:?}: Cancel withdraws");
        assert!(!flow.poll(), "{stage:?}: nothing was dispatched");
        if stage == Stage::Preparing {
            // Escape and the Cancel button run this same command.
            let cancel = crate::commands::PRINT_DIALOG_START + CANCEL as u32;
            assert_eq!(flow.window_command(cancel), Some(true));
        } else {
            assert_eq!(flow.try_dismiss(), Dismissal::Withdrawn);
        }
        assert!(!flow.active(), "{stage:?}: the modal dialog is gone");
        assert_eq!(flow.submission_pending(), None);
        assert!(withdrawn(&flow, ticket), "{stage:?}");
        assert!(flow.worker.as_ref().unwrap().cancel.load(Ordering::Acquire));
        release.send(()).unwrap();
        drain(&mut flow);
        assert!(
            service.submitted.lock().unwrap().is_empty(),
            "{stage:?}: a withdrawn Print never reaches the service"
        );
        assert!(
            withdrawn(&flow, ticket),
            "{stage:?}: the late answer is ignored"
        );
        assert!(!flow.finish_preparation_for_test());
    }
}

#[test]
fn dropping_the_flow_withdraws_a_print_still_being_prepared() {
    let service = Arc::new(ServiceDouble::default());
    let mut flow = ready_to_print(service.clone(), "Draft");
    let (hold, reached, release) = hold_at(Stage::Prepared);
    flow.hold = Some(hold);
    flow.submit();
    reached.recv().unwrap();
    let thread = flow.worker.as_mut().unwrap().thread.take().unwrap();
    drop(flow);
    release.send(()).unwrap();
    thread.join().unwrap();
    assert!(service.submitted.lock().unwrap().is_empty());
}

#[test]
fn after_dispatch_cancel_waits_for_the_services_answer() {
    for answer in [Ok(7), Err(Error::Uncertain)] {
        let (entered, service_has_it) = mpsc::channel();
        let (reply, replies) = mpsc::channel();
        let entered = std::sync::Mutex::new(entered);
        let replies = std::sync::Mutex::new(replies);
        let service = Arc::new(ServiceDouble {
            on_submit: Some(Box::new(move || {
                let _ = entered.lock().unwrap().send(());
                replies
                    .lock()
                    .unwrap()
                    .recv()
                    .unwrap_or(Err(Error::Cancelled))
            })),
            ..ServiceDouble::default()
        });
        let mut flow = ready_to_print(service, "Draft");
        flow.submit();
        let ticket = flow.submission_pending().unwrap();
        assert!(flow.finish_preparation_for_test());
        service_has_it.recv().unwrap();
        assert!(!flow.target_enabled(CANCEL), "nothing sent is recalled");
        assert!(flow.poll(), "the dialog redraws once the job is sent");
        assert_eq!(flow.try_dismiss(), Dismissal::Waiting);
        let cancel = crate::commands::PRINT_DIALOG_START + CANCEL as u32;
        assert_eq!(flow.window_command(cancel), Some(false));
        assert!(flow.active());
        assert_eq!(flow.submission_pending(), Some(ticket));
        reply.send(answer.clone()).unwrap();
        finish_worker(&mut flow);
        let receipt = flow.submission_receipt().unwrap();
        assert_eq!(receipt.ticket, ticket);
        match answer {
            Ok(_) => assert!(matches!(
                receipt.outcome,
                SubmissionOutcome::Accepted { id: 7, .. }
            )),
            Err(_) => assert!(matches!(
                receipt.outcome,
                SubmissionOutcome::Failed {
                    uncertain: true,
                    ..
                }
            )),
        }
        assert!(flow.target_enabled(CANCEL));
        assert_eq!(flow.try_dismiss(), Dismissal::Closed);
        assert!(!flow.active());
    }
}

#[test]
fn a_withdrawn_preparation_cannot_touch_a_newer_print_request() {
    let service = Arc::new(ServiceDouble::default());
    let mut flow = ready_to_print(service.clone(), "First");
    let (hold, reached, release) = hold_at(Stage::Prepared);
    flow.hold = Some(hold);
    flow.submit();
    let first = flow.submission_pending().unwrap();
    reached.recv().unwrap();
    assert_eq!(flow.try_dismiss(), Dismissal::Withdrawn);
    flow.hold = None;
    // The new dialog's discovery queues behind the withdrawn worker.
    flow.open(Document::text("Second", "Second text"));
    assert!(flow.pending.is_some());
    release.send(()).unwrap();
    drain(&mut flow);
    flow.preview_dirty = false;
    assert!(flow.active());
    assert!(!flow.uncertain && !flow.completed && flow.complaint.is_none());
    assert!(withdrawn(&flow, first));
    assert!(service.submitted.lock().unwrap().is_empty());
    flow.submit();
    let second = flow.submission_pending().unwrap();
    assert_ne!(second, first);
    drain(&mut flow);
    assert!(matches!(
        &flow.submission_receipt().unwrap(),
        SubmissionReceipt { ticket, outcome: SubmissionOutcome::Accepted { id: 42, .. } }
            if *ticket == second
    ));
    assert_eq!(*service.submitted_titles.lock().unwrap(), ["Second"]);
}

#[test]
fn a_print_whose_preparation_fails_or_panics_settles_as_withdrawn() {
    let scratch = crate::test_support::Directory::new("printing-preparation-fails");
    let not_a_directory = scratch.join("file");
    seeddesk_atomic_file::write(&not_a_directory, b"").unwrap();
    let service = Arc::new(ServiceDouble::default());
    let mut flow = ready_to_print(service.clone(), "Draft");
    flow.cache_directory = Some(not_a_directory);
    flow.submit();
    let ticket = flow.submission_pending().unwrap();
    assert!(!flow.finish_preparation_for_test());
    drain(&mut flow);
    assert_eq!(flow.submission_pending(), None);
    let receipt = flow.submission_receipt().unwrap();
    assert_eq!(receipt.ticket, ticket);
    assert!(matches!(
        receipt.outcome,
        SubmissionOutcome::Failed {
            uncertain: false,
            ..
        }
    ));
    assert!(flow.complaint.is_some());

    let mut flow = ready_to_print(service.clone(), "Draft");
    let hold: Hold = Arc::new(|stage| {
        if stage == Stage::Prepared {
            panic!("injected preparation panic");
        }
    });
    flow.hold = Some(hold);
    flow.submit();
    let admission = flow.preparation.clone().unwrap();
    assert!(!flow.finish_preparation_for_test());
    assert_eq!(admission.phase(), Phase::Withdrawn);
    let thread = flow.worker.as_mut().unwrap().thread.take().unwrap();
    assert!(thread.join().is_err());
    assert!(flow.target_enabled(CANCEL));
    assert_eq!(flow.try_dismiss(), Dismissal::Withdrawn);
    assert!(!flow.active());
    assert!(service.submitted.lock().unwrap().is_empty());
}

#[test]
fn normal_poll_reports_a_preparation_panic_as_a_known_failure() {
    for stage in [Stage::Preparing, Stage::Prepared] {
        let service = Arc::new(ServiceDouble::default());
        let mut flow = ready_to_print(service.clone(), "Draft");
        flow.hold = Some(Arc::new(move |now| {
            if now == stage {
                panic!("injected preparation panic");
            }
        }));
        flow.submit();
        let ticket = flow.submission_pending().unwrap();
        let admission = flow.preparation.clone().unwrap();
        let thread = flow.worker.as_mut().unwrap().thread.take().unwrap();
        assert!(thread.join().is_err());
        assert_eq!(admission.phase(), Phase::Withdrawn);

        // Poll the disconnected worker before any dismissal can settle it.
        assert!(flow.poll());
        assert_eq!(flow.submission_pending(), None);
        let receipt = flow.submission_receipt().unwrap();
        assert_eq!(receipt.ticket, ticket);
        assert!(matches!(
            &receipt.outcome,
            SubmissionOutcome::Failed { error, uncertain: false }
                if *error == crate::document::SaveError::Owned(crate::localization::owned(
                    "Printing could not start. Close this dialog and try again.", &[], None,
                ))
        ));
        assert!(!flow.uncertain && !flow.completed);
        assert!(flow.complaint.is_some());
        assert!(service.submitted.lock().unwrap().is_empty());
        assert!(flow.target_enabled(CANCEL));
        assert_eq!(flow.try_dismiss(), Dismissal::Closed);
        assert!(!flow.active());
        assert!(flow.wait().is_none());
    }
}

#[test]
fn normal_poll_keeps_a_dispatched_or_unproven_disconnect_uncertain() {
    for forget_phase in [false, true] {
        let service = Arc::new(ServiceDouble {
            on_submit: Some(Box::new(|| {
                panic!("injected panic after the service received the document");
            })),
            ..ServiceDouble::default()
        });
        let mut flow = ready_to_print(service.clone(), "Draft");
        flow.submit();
        let ticket = flow.submission_pending().unwrap();
        let admission = flow.preparation.clone().unwrap();
        let worker = flow.worker.as_mut().unwrap();
        assert!(worker.thread.take().unwrap().join().is_err());
        assert_eq!(admission.phase(), Phase::Dispatched);
        assert_eq!(service.submitted.lock().unwrap().len(), 1);
        if forget_phase {
            worker.admission = None;
        }

        assert!(flow.poll());
        assert_eq!(flow.submission_pending(), None);
        let receipt = flow.submission_receipt().unwrap();
        assert_eq!(receipt.ticket, ticket);
        assert!(matches!(
            &receipt.outcome,
            SubmissionOutcome::Failed { error, uncertain: true }
                if *error == crate::document::SaveError::Owned(crate::localization::owned(
                    "The print worker stopped before confirming the result. Check the printer queue before trying again.",
                    &[], None,
                ))
        ));
        assert!(flow.uncertain);
        assert!(flow.target_enabled(CANCEL));
        assert_eq!(flow.try_dismiss(), Dismissal::Closed);
        assert!(!flow.active());
        assert!(flow.wait().is_none());
    }
}

struct RestoreAppearance(seeddesk_ui::appearance::Snapshot);
impl Drop for RestoreAppearance {
    fn drop(&mut self) {
        seeddesk_ui::appearance::adopt(self.0.clone());
    }
}

fn appearance_snapshot(
    theme: &str,
    high_contrast: bool,
    interface_font: seeddesk_ui::appearance::InterfaceFont,
    text_size: seeddesk_ui::appearance::TextSize,
) -> seeddesk_ui::appearance::Snapshot {
    let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
    snapshot.preferences.theme =
        seeddesk_ui::appearance::theme::ThemeName::new(theme).expect("shipped theme name");
    snapshot.preferences.high_contrast = high_contrast;
    snapshot.preferences.interface_font = interface_font;
    snapshot.preferences.text_size = text_size;
    snapshot
}

fn worker_rendered_preview(doc: &Document, setup: PageSetup) -> Picture {
    let service = Arc::new(ServiceDouble::default());
    let mut flow = flow_with_spooler(service);
    flow.open(doc.clone());
    finish_worker(&mut flow);
    flow.settings.page = setup;
    flow.preview_dirty = true;
    flow.update_preview();
    finish_worker(&mut flow);
    flow.preview.expect("preview worker produced a page bitmap")
}

fn darkest_rgb(picture: &Picture) -> [u8; 3] {
    picture
        .pixels()
        .iter()
        .copied()
        .map(|pixel| {
            [
                ((pixel >> 16) & 0xff) as u8,
                ((pixel >> 8) & 0xff) as u8,
                (pixel & 0xff) as u8,
            ]
        })
        .min_by_key(|rgb| u32::from(rgb[0]) + u32::from(rgb[1]) + u32::from(rgb[2]))
        .expect("non-empty page")
}

#[test]
fn printed_pages_and_pdfs_match_preview_worker_across_appearances() {
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};

    let _restore = RestoreAppearance(appearance::current());
    appearance::adopt(Snapshot::default());

    let mut doc = document(4);
    doc.push(Content::Text(
        "A long paragraph that wraps across multiple lines so pagination exercises font metrics consistently even when the UI selects a wider serif or themed face.".into(),
    ));
    doc.push(Content::Table(vec![
        vec!["Column A".into(), "Column B".into()],
        vec![
            "Value 1 with wrapping text inside a table cell".into(),
            "Value 2".into(),
        ],
    ]));
    doc.push(Content::Picture(
        Picture::new(4, 4, vec![0xff20_4080; 16]).unwrap(),
    ));
    let setup = PageSetup::default();
    let options = OutputOptions {
        pages_per_sheet: 2,
        ..OutputOptions::default()
    };
    let directory = crate::test_support::Directory::new("printing-appearance-independence");

    let worker_preview = worker_rendered_preview(&doc, setup);
    let baseline_pdf = pdf(&doc, setup, &AtomicBool::new(false)).unwrap();
    let baseline_pdf_options =
        pdf_with_options(&doc, setup, &options, &AtomicBool::new(false)).unwrap();

    for (theme, high_contrast, font, size) in [
        (
            "original",
            false,
            InterfaceFont::Original,
            TextSize::STANDARD,
        ),
        ("original", true, InterfaceFont::Original, TextSize::LARGEST),
        ("bobbin", false, InterfaceFont::Original, TextSize::STANDARD),
        ("bobbin", true, InterfaceFont::Original, TextSize::STANDARD),
        ("paper", false, InterfaceFont::Original, TextSize::STANDARD),
        ("paper", true, InterfaceFont::Serif, TextSize::SMALLEST),
    ] {
        appearance::adopt(appearance_snapshot(theme, high_contrast, font, size));
        let pages = layout(&doc, setup).unwrap();
        let rendered = pages.render(&doc, 0).unwrap();
        let differing = rendered
            .pixels()
            .iter()
            .zip(worker_preview.pixels())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            rendered.width() == worker_preview.width()
                && rendered.height() == worker_preview.height()
                && differing == 0,
            "rendered page diverged ({differing} differing pixels) under theme={theme}, high_contrast={high_contrast}, font={font:?}, size={size:?} (darkest rendered {:?} vs worker {:?})",
            darkest_rgb(&rendered),
            darkest_rgb(&worker_preview),
        );
        let rendered_pdf = pdf(&doc, setup, &AtomicBool::new(false)).unwrap();
        assert!(
            rendered_pdf == baseline_pdf,
            "pdf() diverged under theme={theme}, high_contrast={high_contrast}, font={font:?}, size={size:?} ({} vs {} bytes)",
            rendered_pdf.len(),
            baseline_pdf.len(),
        );
        let rendered_pdf_options =
            pdf_with_options(&doc, setup, &options, &AtomicBool::new(false)).unwrap();
        assert!(
            rendered_pdf_options == baseline_pdf_options,
            "pdf_with_options() diverged under theme={theme}, high_contrast={high_contrast}, font={font:?}, size={size:?} ({} vs {} bytes)",
            rendered_pdf_options.len(),
            baseline_pdf_options.len(),
        );
        let written_path = directory.join(format!("{theme}-{high_contrast}.pdf"));
        write_pdf(
            &doc,
            setup,
            &options,
            &AtomicBool::new(false),
            &written_path,
        )
        .unwrap();
        let written_bytes = std::fs::read(&written_path).unwrap();
        assert!(
            written_bytes == baseline_pdf_options,
            "write_pdf() diverged under theme={theme}, high_contrast={high_contrast}, font={font:?}, size={size:?}",
        );
    }
}

#[test]
fn print_dialog_controls_follow_appearance_while_preview_matches_worker() {
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};

    let _restore = RestoreAppearance(appearance::current());
    appearance::adopt(Snapshot::default());

    let doc = document(3);
    let worker_preview = worker_rendered_preview(&doc, PageSetup::default());

    let render_dialog = |theme: &str, high_contrast: bool| -> (Picture, Vec<u8>, Rect) {
        appearance::adopt(appearance_snapshot(
            theme,
            high_contrast,
            InterfaceFont::Original,
            TextSize::STANDARD,
        ));
        let mut dialog_flow = flow();
        load_office(&mut dialog_flow);
        let preview = dialog_flow.preview.clone().expect("fixture preview");
        let mut pixels = vec![0; 800 * 600 * 4];
        dialog_flow.paint(&mut Canvas::new(&mut pixels, 800, 600, 1));
        (preview, pixels, dialog_flow.settings_area)
    };

    let mut settings_samples = Vec::new();
    for (theme, high_contrast) in [
        ("original", false),
        ("original", true),
        ("bobbin", false),
        ("bobbin", true),
        ("paper", false),
        ("paper", true),
    ] {
        let (preview, frame, settings_area) = render_dialog(theme, high_contrast);
        let differing = preview
            .pixels()
            .iter()
            .zip(worker_preview.pixels())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            preview.width() == worker_preview.width()
                && preview.height() == worker_preview.height()
                && differing == 0,
            "gallery fixture preview diverged ({differing} differing pixels) from worker under theme={theme}, high_contrast={high_contrast} (darkest {:?} vs worker {:?})",
            darkest_rgb(&preview),
            darkest_rgb(&worker_preview),
        );
        let mut region = Vec::new();
        for y in settings_area.y..settings_area.bottom() {
            let start = ((y * 800 + settings_area.x) * 4) as usize;
            let end = ((y * 800 + settings_area.right()) * 4) as usize;
            region.extend_from_slice(&frame[start..end]);
        }
        settings_samples.push((theme, high_contrast, region));
    }

    // Light vs dark and normal vs high contrast still change the dialog controls.
    assert!(
        settings_samples[0].2 != settings_samples[1].2,
        "original normal vs high contrast controls must differ"
    );
    assert!(
        settings_samples[2].2 != settings_samples[3].2,
        "bobbin normal vs high contrast controls must differ"
    );
    assert!(
        settings_samples[4].2 != settings_samples[5].2,
        "paper normal vs high contrast controls must differ"
    );
    assert!(
        settings_samples[0].2 != settings_samples[4].2,
        "dark vs light controls must differ"
    );
}

#[test]
fn printed_page_rendering_preserves_caller_recording_and_trusted_state() {
    use seeddesk_ui::appearance::{self, InterfaceFont, TextSize, TrustedSurface};

    let _restore = RestoreAppearance(appearance::current());
    appearance::adopt(appearance_snapshot(
        "bobbin",
        true,
        InterfaceFont::Serif,
        TextSize::LARGEST,
    ));

    let mut doc = Document::text("Secret print title", "Printed body line");
    doc.push(Content::Table(vec![
        vec!["Col".into()],
        vec!["Cell".into()],
    ]));
    doc.push(Content::Picture(
        Picture::new(2, 2, vec![0xff33_6699; 4]).unwrap(),
    ));

    let mut ui_pixels = vec![0; 120 * 40 * 4];
    let _trusted_masks = crate::canvas::track_trusted_masks();
    {
        let mut canvas = Canvas::new(&mut ui_pixels, 120, 40, 1);
        canvas.fill(Rect::new(0, 0, 120, 40), 0xff10_2030);
        let _trusted = TrustedSurface::enter();
        let pages = layout(&doc, PageSetup::default()).unwrap();
        let _ = pages.render(&doc, 0).unwrap();
        let _ = pdf(&doc, PageSetup::default(), &AtomicBool::new(false)).unwrap();
    }
    let ui_mask = crate::canvas::take_trusted_mask(&ui_pixels, 120, 40)
        .expect("caller trusted mask stays recorded");
    assert!(
        ui_mask.iter().all(|&pixel| pixel == 0),
        "trusted printing calls must not mark the caller's untrusted pixels"
    );

    let ((), shown) = crate::shown_text::recording(Vec::new(), (1, (120, 40)), || {
        let mut canvas = Canvas::new(&mut ui_pixels, 120, 40, 1);
        let ui_text = Text::new().unwrap();
        ui_text.draw(&mut canvas, 4, 20, "Caller UI label", 12.0, 0xffff_ffff);
        let pages = layout(&doc, PageSetup::default()).unwrap();
        let _ = pages.render(&doc, 0).unwrap();
        let _ = pdf(&doc, PageSetup::default(), &AtomicBool::new(false)).unwrap();
    });
    let recorded: Vec<&str> = shown.lines().iter().map(|line| &*line.text).collect();
    assert_eq!(
        recorded,
        ["Caller UI label"],
        "rendering a printed page must not inject document text into the caller's shown_text"
    );
}

/// Native interaction supplied by the window crate to the print integration cases.
/// This keeps print internals private and avoids a reverse dev dependency.
pub trait WindowDriver: Sized {
    fn open(id: &'static str, width: i32, height: i32, flow: Flow, document: EditingHost) -> Self;
    fn flow(&self) -> &Flow;
    fn flow_mut(&mut self) -> &mut Flow;
    fn document(&self) -> &EditingHost;
    fn pixels(&self) -> Vec<u8>;
    fn copied_text(&self) -> Option<String>;
    fn click_in(&mut self, area: Rect) -> &mut Self;
    fn type_text(&mut self, text: &str) -> &mut Self;
    fn chord(
        &mut self,
        modifiers: smithay_client_toolkit::seat::keyboard::Modifiers,
        key: smithay_client_toolkit::seat::keyboard::Keysym,
    ) -> &mut Self;
    fn press_key(&mut self, key: crate::keys::Key) -> &mut Self;
    fn put_text_on_clipboard(&mut self, text: &str) -> &mut Self;
    fn settle_transfers(&mut self) -> &mut Self;
    fn repaint(&mut self) -> &mut Self;
    fn regional_changed(&mut self, direction: bool) -> &mut Self;
    fn move_to(&mut self, x: f64, y: f64) -> &mut Self;
    fn press(&mut self, button: u32) -> &mut Self;
    fn release(&mut self, button: u32) -> &mut Self;
}
