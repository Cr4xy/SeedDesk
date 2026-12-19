//! Close consumes the print operation it observed, independently of save workers.
use super::*;
use seeddesk_app_documents::printing::{self, Spooler, SubmissionOutcome};
use seeddesk_printing::{DocumentSnapshot, Error, Options, Printer, Snapshot};
use std::sync::{atomic::AtomicBool, mpsc, Arc, Mutex};

type PrintAnswer = Result<u32, Error>;
struct ControlledPrinter(Mutex<mpsc::Receiver<PrintAnswer>>);
fn printer() -> Printer {
    Printer {
        name: "Office".into(),
        state: "Ready".into(),
        accepting: true,
        media: vec!["iso_a4_210x297mm".into()],
        sides: vec!["one-sided".into()],
        color: vec!["monochrome".into()],
        formats: vec!["application/pdf".into()],
        max_copies: 1,
        defaults: Options {
            media: "iso_a4_210x297mm".into(),
            sides: "one-sided".into(),
            color: "monochrome".into(),
            copies: 1,
        },
        ..Default::default()
    }
}
impl Spooler for ControlledPrinter {
    fn printers(&self) -> Result<Snapshot, Error> {
        Ok(Snapshot {
            printers: vec![printer()],
            ..Default::default()
        })
    }
    fn printer(&self, name: &str) -> Result<Printer, Error> {
        assert_eq!(name, "Office");
        Ok(printer())
    }
    fn submit(
        &self,
        _: &Printer,
        _: &Options,
        document: &DocumentSnapshot,
        _: &AtomicBool,
    ) -> PrintAnswer {
        assert!(!document.is_empty());
        // Dropping the sole sender on assertion failure also releases the
        // worker. Tests decide completion order through receipts, never sleeps.
        self.0
            .lock()
            .unwrap()
            .recv()
            .unwrap_or(Err(Error::Cancelled))
    }
}
fn open_print(app: &mut App) -> mpsc::Sender<PrintAnswer> {
    let (sender, receiver) = mpsc::channel();
    app.print = printing::Flow::with_spooler(Arc::new(ControlledPrinter(Mutex::new(receiver))))
        .with_pdf_service(app.save_order.clone());
    let document = crate::printing::document(app).unwrap();
    app.print.open(document);
    app.print.finish_work_for_test();
    assert!(app.print.settings.ready());
    assert!(app.print.submission_ticket().is_none());
    sender
}
fn submit(app: &mut App) -> printing::SubmissionTicket {
    assert_eq!(
        app.print
            .window_command(seeddesk_app_documents::commands::PRINT_DIALOG_START + 10),
        Some(true)
    );
    assert!(app.print.finish_preparation_for_test());
    app.print.submission_pending().unwrap()
}
fn begin_save(app: &mut App, scratch: &ScratchStore) {
    app.tabs[0].document.insert("saved draft");
    app.write_file(0, &scratch.path("saved.txt"));
    assert!(app.saves.busy());
}

#[test]
fn older_save_queued_close_cannot_retire_a_newer_pending_or_settled_print() {
    for settled_first in [false, true] {
        for answer in [Ok(42), Err(Error::Uncertain)] {
            let (mut app, scratch) = App::scratch("close-print-newer");
            let completion = open_print(&mut app);
            begin_save(&mut app, &scratch);
            assert!(!app.request_close());
            let ticket = submit(&mut app);
            if settled_first {
                completion.send(answer.clone()).unwrap();
                app.print.finish_work_for_test();
            }
            app.finish_saves_for_test();
            assert!(!app.close_ready());
            assert!(!app.closing_window);
            assert!(app.print.active());
            assert_eq!(app.print.submission_ticket(), Some(ticket));
            if !settled_first {
                assert_eq!(app.print.submission_pending(), Some(ticket));
                completion.send(answer.clone()).unwrap();
                app.print.finish_work_for_test();
            }
            assert_eq!(app.print.submission_receipt().unwrap().ticket, ticket);
            assert!(
                !app.close_ready(),
                "settlement cannot revive an obsolete Close"
            );
            assert_eq!(app.tabs[0].document.text(), "saved draft");
        }
    }
}

#[test]
fn close_waits_for_its_exact_print_receipt_and_preserves_failure() {
    for answer in [Ok(42), Err(Error::Uncertain)] {
        let (mut app, _scratch) = App::scratch("close-print-observed");
        let completion = open_print(&mut app);
        let ticket = submit(&mut app);
        assert!(!app.request_close());
        assert!(!app.close_ready());
        assert_eq!(app.print.submission_pending(), Some(ticket));
        app.print.dismiss();
        assert!(
            app.print.active(),
            "a pending submission keeps its result owner"
        );
        completion.send(answer.clone()).unwrap();
        app.print.finish_work_for_test();
        assert_eq!(app.print.submission_receipt().unwrap().ticket, ticket);
        assert_eq!(app.close_ready(), answer.is_ok());
        if answer.is_err() {
            assert!(matches!(
                &app.print.submission_receipt().unwrap().outcome,
                SubmissionOutcome::Failed {
                    uncertain: true,
                    ..
                }
            ));
            assert!(app.print.active());
            assert!(!app.closing_window);
            app.print.dismiss();
            assert!(
                app.request_close(),
                "a new Close may follow the acknowledged failure"
            );
        }
    }
}

#[test]
fn preview_has_no_close_ticket_but_an_observed_pdf_waits_for_its_final_receipt() {
    let (mut app, scratch) = App::scratch("close-pdf-observed");
    let _completion = open_print(&mut app);
    assert!(app.print.submission_ticket().is_none());
    assert!(app.request_close(), "preview is not an admitted Print");
    let path = scratch.path("printed.pdf");
    app.print.save_pdf(path.clone());
    let ticket = app.print.submission_pending().unwrap();
    assert!(!app.request_close());
    assert!(!app.close_ready());
    app.print.finish_work_for_test();
    assert!(matches!(
        &app.print.submission_receipt().unwrap().outcome,
        SubmissionOutcome::SavedPdf { path: saved } if saved == &path
    ));
    assert_eq!(app.print.submission_receipt().unwrap().ticket, ticket);
    assert!(app.close_ready());
    assert!(std::fs::read(path).unwrap().starts_with(b"%PDF"));
}
