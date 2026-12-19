use std::sync::atomic::AtomicBool;

use seeddesk_app_ui::clipboard::{Clipboard, TYPES};

use super::data::{Dataset, Error, PAGE_SIZE};
use super::model::test_support::{self, finish, take};
use super::*;

const NAMES: &str = "# tiny fixture written for Settings\n002B; PLUS SIGN\n0041; LATIN CAPITAL LETTER A\n00B1; PLUS-MINUS SIGN\n3400..34FF; CJK UNIFIED IDEOGRAPH-*\n18CFF; KHITAN SMALL SCRIPT CHARACTER-*\n1F600; GRINNING FACE\n";
const ALIASES: &str = "0000;NULL;control\n0000;NUL;abbreviation\n0041;LETTER A;alternate\n00B1;PLUS OR MINUS;CORRECTION\n00B1;PM;abbreviation\n";
fn cancel() -> AtomicBool {
    AtomicBool::new(false)
}
pub(super) fn dataset() -> Dataset {
    Dataset::parse(NAMES.into(), ALIASES.into(), &cancel()).unwrap()
}
fn scalar(value: u32) -> Scalar {
    Scalar::from_u32(value).unwrap()
}

#[test]
fn pinned_bundled_sources_decode_and_review_real_names_and_aliases() {
    assert_eq!(UNICODE_VERSION, "18.0.0");
    let data = Dataset::load(&cancel()).expect("the embedded source passes its exact pins");
    let minus = data.search("U+00B1", None, &cancel()).unwrap();
    assert_eq!(minus.rows.len(), 1);
    assert_eq!(minus.rows[0].name.as_deref(), Some("PLUS-MINUS SIGN"));
    assert_eq!(
        minus.rows[0].scalar.value().to_string().as_bytes(),
        &[0xC2, 0xB1]
    );

    let nul = data.search("U+0000", None, &cancel()).unwrap();
    assert_eq!(nul.rows[0].name, None);
    assert!(nul.rows[0]
        .aliases
        .iter()
        .any(|alias| alias.name == "NUL" && alias.kind == AliasKind::Abbreviation));

    let supplementary = data.search("U+1F600", None, &cancel()).unwrap();
    assert_eq!(supplementary.rows[0].name.as_deref(), Some("GRINNING FACE"));
    let first = data.search("cjk ideograph", None, &cancel()).unwrap();
    let next = data.search("cjk ideograph", first.next, &cancel()).unwrap();
    assert_eq!(first.rows.len(), PAGE_SIZE);
    assert!(first.next.is_some());
    assert!(next.rows[0].scalar > first.rows.last().unwrap().scalar);
}

#[test]
fn plus_minus_reviews_the_exact_scalar_name_and_aliases() {
    let page = dataset().search("plus minus", None, &cancel()).unwrap();
    assert_eq!(page.rows.len(), 1);
    let row = &page.rows[0];
    assert_eq!(row.scalar, scalar(0xB1));
    assert_eq!(row.scalar.codepoint(), "U+00B1");
    assert_eq!(row.scalar.value(), '±');
    assert_eq!(row.name.as_deref(), Some("PLUS-MINUS SIGN"));
    assert_eq!(row.aliases[0].kind, AliasKind::Correction);
    assert_eq!(row.aliases[1].name, "PM");
    assert_eq!(
        dataset().search("PLUSMINUS", None, &cancel()).unwrap().rows,
        page.rows
    );
    assert_eq!(
        dataset().search("pm", None, &cancel()).unwrap().rows,
        page.rows
    );
}

#[test]
fn alias_only_controls_keep_all_aliases_without_inventing_a_formal_name() {
    let page = dataset().search("nul", None, &cancel()).unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].scalar, scalar(0));
    assert_eq!(page.rows[0].name, None);
    assert_eq!(page.rows[0].aliases.len(), 2);
    assert_eq!(page.rows[0].aliases[1].kind, AliasKind::Abbreviation);
}

#[test]
fn range_results_are_complete_across_pages_and_identity_is_never_an_ordinal() {
    let data = dataset();
    let mut after = None;
    let mut found = Vec::new();
    loop {
        let page = data.search("cjk ideograph", after, &cancel()).unwrap();
        assert!(page.rows.len() <= PAGE_SIZE);
        for row in &page.rows {
            assert_eq!(
                row.name,
                Some(format!(
                    "CJK UNIFIED IDEOGRAPH-{:04X}",
                    row.scalar.value() as u32
                ))
            );
        }
        found.extend(page.rows.iter().map(|row| row.scalar));
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(found, (0x3400..=0x34FF).map(scalar).collect::<Vec<_>>());
    assert_eq!(
        data.search("18cff", None, &cancel()).unwrap().rows[0]
            .name
            .as_deref(),
        Some("KHITAN SMALL SCRIPT CHARACTER-18CFF")
    );
    assert_eq!(
        data.search("ideograph340f", None, &cancel()).unwrap().rows[0].scalar,
        scalar(0x340F)
    );
    assert_eq!(
        data.search("U+1F600", None, &cancel()).unwrap().rows[0]
            .scalar
            .value()
            .len_utf8(),
        4
    );
    assert_eq!(
        data.search("u+0378", None, &cancel()).unwrap().rows[0].name,
        None
    );
    for text in ["U+D800", "U+DFFF", "U+110000", "U+XYZ0", "U+"] {
        assert!(matches!(
            data.search(text, None, &cancel()),
            Err(Error::Query(_))
        ));
    }
    assert!(Scalar::from_u32(0xD800).is_none());
}

#[test]
fn malformed_sources_fail_instead_of_emitting_invalid_or_partial_results() {
    for source in [
        "D800;SURROGATE",
        "D7FF..E000;INVALID-*",
        "0042..0041;REVERSED-*",
        "0041..0042;NO PATTERN",
        "0041;A*B",
        "0041;A\n0041;B",
        "110000;INVALID",
        "0041;A;EXTRA",
    ] {
        assert!(
            Dataset::parse(source.into(), String::new(), &cancel()).is_err(),
            "{source}"
        );
    }
    for aliases in [
        "DFFF;BAD;control",
        "0041;A;unknown",
        "0042;B;alternate\n0041;A;control",
        "0041;A;control;EXTRA",
    ] {
        assert!(
            Dataset::parse(NAMES.into(), aliases.into(), &cancel()).is_err(),
            "{aliases}"
        );
    }
    assert!(matches!(
        dataset().search("plus", None, &AtomicBool::new(true)),
        Err(Error::Cancelled)
    ));
}

#[test]
fn only_the_newest_query_runs_after_the_cancelled_worker_and_old_rows_cannot_copy() {
    let (mut model, deliveries) = test_support::fixture(dataset());
    model.search("plus minus".into());
    finish(&mut model, take(&deliveries));
    assert!(model.select(scalar(0xB1)));
    model.search("plus".into());
    let older = take(&deliveries);
    // Simulate a result already produced immediately before the newer input.
    let old_answer = older.request.run();
    model.search("latin".into());
    model.search("grinning".into());
    assert!(
        deliveries.borrow().is_empty(),
        "one physical worker until completion"
    );
    assert_eq!(model.copy_intent(scalar(0xB1)), Err(CopyFailure::Pending));
    assert!(!model.select(scalar(0xB1)));
    older.send.send(old_answer).unwrap();
    model.poll();
    assert_eq!(model.state(), &State::Searching);
    let newest = take(&deliveries);
    assert_eq!(newest.request.typed, "grinning");
    finish(&mut model, newest);
    assert_eq!(model.rows()[0].scalar, scalar(0x1F600));
    assert_eq!(model.selected(), None);
}

#[test]
fn close_clears_the_cache_and_late_success_cannot_reopen_or_retain_the_data() {
    let (mut model, deliveries) = test_support::fixture(dataset());
    let session = test_support::session(&model);
    model.search("plus minus".into());
    let delivery = take(&deliveries);
    let answer = delivery.request.run();
    assert!(session.loaded());
    let weak = session.weak_data();
    model.close();
    assert!(!session.loaded());
    assert!(
        weak.upgrade().is_none(),
        "neither a queued reply nor a finished worker holds the dataset"
    );
    assert!(matches!(delivery.request.run(), Err(Error::Cancelled)));
    delivery.send.send(answer).unwrap();
    assert!(!model.poll());
    assert_eq!(model.state(), &State::Closed);
    assert!(model.rows().is_empty());
    assert_eq!(model.copy_intent(scalar(0xB1)), Err(CopyFailure::Closed));
}

#[test]
fn review_and_selection_never_copy_and_explicit_copy_keeps_a_native_snapshot() {
    let (mut model, deliveries) = test_support::fixture(dataset());
    let mut clipboard = Clipboard::in_process();
    clipboard.hold(vec![(TYPES[0].into(), b"previous".to_vec())]);
    model.search("plus minus".into());
    finish(&mut model, take(&deliveries));
    assert_eq!(
        model.copy_intent(scalar(0xB1)),
        Err(CopyFailure::NoSelection)
    );
    assert!(model.select(scalar(0xB1)));
    assert_eq!(model.review().unwrap().scalar, scalar(0xB1));
    assert_eq!(&*clipboard.held(TYPES[0]).unwrap(), b"previous");
    assert_eq!(
        model.copy_intent(scalar(0xB1)).unwrap().bytes(),
        "±".as_bytes()
    );
    assert_eq!(
        model.copy_to(&mut clipboard, scalar(0x41)),
        Err(CopyFailure::SelectionChanged)
    );
    assert_eq!(
        model.copy_to(&mut clipboard, scalar(0xB1)),
        Err(CopyFailure::Unavailable),
        "no input serial"
    );
    assert_eq!(&*clipboard.held(TYPES[0]).unwrap(), b"previous");
    clipboard.serial(7);
    model.copy_to(&mut clipboard, scalar(0xB1)).unwrap();
    let snapshot = clipboard.held(TYPES[0]).unwrap();
    for format in TYPES {
        assert_eq!(&*clipboard.held(format).unwrap(), "±".as_bytes());
    }
    model.close();
    assert_eq!(&*snapshot, "±".as_bytes());
    assert_eq!(&*clipboard.held(TYPES[0]).unwrap(), "±".as_bytes());
}

#[test]
fn empty_no_match_error_and_disconnected_states_are_distinct() {
    let (mut model, deliveries) = test_support::fixture(dataset());
    model.first_page();
    finish(&mut model, take(&deliveries));
    assert_eq!(model.state(), &State::Empty);
    model.search("not a unicode name".into());
    finish(&mut model, take(&deliveries));
    assert_eq!(model.state(), &State::NoMatch);
    model.search("U+D800".into());
    finish(&mut model, take(&deliveries));
    assert!(matches!(model.state(), State::Error(_)));
    model.search("plus".into());
    drop(take(&deliveries));
    assert!(model.poll());
    assert_eq!(model.state(), &State::Unavailable);
}

#[test]
fn changing_pages_invalidates_the_old_review_and_keeps_every_page_reachable() {
    let (mut model, deliveries) = test_support::fixture(dataset());
    model.search("cjk".into());
    finish(&mut model, take(&deliveries));
    assert_eq!(model.rows()[0].scalar, scalar(0x3400));
    assert!(model.select(scalar(0x3400)));
    assert!(model.has_next());
    assert!(model.next_page());
    assert!(model.review().is_none());
    assert_eq!(model.copy_intent(scalar(0x3400)), Err(CopyFailure::Pending));
    finish(&mut model, take(&deliveries));
    assert_eq!(model.rows()[0].scalar, scalar(0x3440));
    assert_eq!(model.selected(), None);
    model.first_page();
    finish(&mut model, take(&deliveries));
    assert_eq!(model.rows()[0].scalar, scalar(0x3400));
}

#[test]
fn reopening_waits_for_the_old_physical_worker_but_rejects_its_answer() {
    let (mut model, deliveries) = test_support::fixture(dataset());
    model.search("plus minus".into());
    let old = take(&deliveries);
    let answer = old.request.run();
    model.close();
    model.open();
    assert_eq!(model.state(), &State::Loading);
    assert!(deliveries.borrow().is_empty());
    old.send.send(answer).unwrap();
    assert!(!model.poll());
    assert_eq!(model.state(), &State::Loading);
    let fresh = take(&deliveries);
    assert!(!std::sync::Arc::ptr_eq(
        &old.request.session,
        &fresh.request.session
    ));
    // The fresh loader's empty answer is independently delivered. No timing,
    // background thread or production-sized fixture is needed for ordering.
    fresh
        .send
        .send(Ok(super::data::Page {
            rows: Vec::new(),
            next: None,
        }))
        .unwrap();
    assert!(model.poll());
    assert_eq!(model.state(), &State::Empty);
    assert!(model.rows().is_empty());
}
