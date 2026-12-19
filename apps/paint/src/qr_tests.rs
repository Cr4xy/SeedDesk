//! SeedDesk-authored synthetic pixels and decoder doubles, not QR fixtures.
//! Actual native QR fixtures and process tests live in the safe library target.
use super::*;
use crate::test_support::{hold_work, HeldWork, GIB};

fn source() -> Source {
    Source {
        context: 7,
        revision: 3,
        selection: 11,
        area: None,
    }
}

fn snapshot(source: Source) -> Snapshot {
    Snapshot::new(source, Image::new(4, 4, crate::image::WHITE).unwrap(), None).unwrap()
}

fn empty_decoder(gray: &GrayImage, cancel: &Cancellation) -> Result<Vec<Code>, Failure> {
    assert_eq!(gray.pixels().len(), gray.width() * gray.height());
    assert!(!cancel.is_cancelled());
    Ok(Vec::new())
}

type Answer = Result<Vec<Code>, Failure>;
type Held = HeldWork<Job, Answer>;

fn held() -> (Review, Held) {
    let mut review = Review::new(empty_decoder);
    let requests = hold_work(&mut review.lane);
    (review, requests)
}

fn complete(held: &Held, answer: Answer) -> Job {
    let (job, send) = held.borrow_mut().remove(0);
    send.send(answer).unwrap();
    job
}

fn results(review: &Review) -> &Results {
    match review.state() {
        State::Single(results) | State::Multiple(results) => results,
        state => panic!("expected decoded results, got {state:?}"),
    }
}

#[test]
fn idle_and_poll_never_start_a_decoder_without_an_explicit_request() {
    let (mut review, held) = held();
    review.poll(source());
    review.observe_source(source());
    assert_eq!(review.state(), &State::Idle);
    assert!(!review.needs_poll());
    assert!(held.borrow().is_empty());

    let mut review = Review::new(empty_decoder);
    let id = review.request(snapshot(source()));
    assert!(matches!(review.state(), State::Loading { request, .. } if *request == id));
    review.poll(source());
    assert_eq!(
        review.state(),
        &State::NoneFound {
            request: id,
            source: source()
        }
    );
    assert!(!review.needs_poll());
}

#[test]
fn grayscale_borrows_native_pixels_and_uses_one_byte_per_selected_pixel() {
    let image = Image::from_argb(
        3,
        2,
        vec![
            0xff00_0000,
            0x0000_0000,
            0xff00_0000,
            0xff00_0000,
            0xffff_0000,
            0x8000_0000,
        ],
    )
    .unwrap();
    let before = image.clone();
    let source = Source {
        area: Some(Rect::new(1, 0, 2, 2)),
        ..source()
    };
    let snapshot = Snapshot::new(source, image.clone(), None).unwrap();
    assert_eq!(snapshot.image.argb().as_ptr(), image.argb().as_ptr());
    let gray = GrayImage::from_snapshot(&snapshot, &Cancellation::default()).unwrap();
    assert_eq!((gray.width(), gray.height()), (2, 2));
    assert_eq!(gray.pixels(), &[255, 0, 77, 127]);
    assert_eq!(image, before);
}

#[test]
fn the_existing_shape_mask_whitens_pixels_outside_the_selected_shape() {
    let mut image = Image::from_argb(
        3,
        3,
        vec![
            0xff00_0000,
            0xff00_0000,
            0xffff_ffff,
            0xff00_0000,
            0xff00_0000,
            0xff00_0000,
            0xffff_ffff,
            0xff00_0000,
            0xff00_0000,
        ],
    )
    .unwrap();
    let shape = Arc::new(image.flood_area(0, 0, 0).unwrap());
    // Make the excluded pixels visibly non-white after retaining the mask:
    // ignoring the mask would now change the grayscale result.
    image.set(2, 0, 0xffff_0000);
    image.set(0, 2, 0xff00_00ff);
    let source = Source {
        area: Some(shape.bounds()),
        ..source()
    };
    let snapshot = Snapshot::new(source, image.clone(), Some(Arc::clone(&shape))).unwrap();
    assert!(Arc::ptr_eq(snapshot.shape.as_ref().unwrap(), &shape));
    let gray = GrayImage::from_snapshot(&snapshot, &Cancellation::default()).unwrap();
    assert_eq!((gray.width(), gray.height()), (3, 3));
    assert_eq!(gray.pixels()[2], 255);
    assert_eq!(gray.pixels()[6], 255);
    assert_eq!(gray.pixels()[0], 0);
    assert_eq!(snapshot.image, image);
}

#[test]
fn invalid_or_foreign_selection_snapshots_refuse_before_admission() {
    let image = Image::new(2, 2, crate::image::WHITE).unwrap();
    for area in [
        Rect::new(-1, 0, 1, 1),
        Rect::new(0, 0, 0, 1),
        Rect::new(1, 1, 2, 2),
        Rect::new(i32::MAX, 0, i32::MAX, 1),
    ] {
        let selected = Source {
            area: Some(area),
            ..source()
        };
        assert!(matches!(
            Snapshot::new(selected, image.clone(), None),
            Err(Failure::InvalidSnapshot)
        ));
    }
    let shape = Arc::new(image.flood_area(0, 0, 0).unwrap());
    assert!(matches!(
        Snapshot::new(source(), image.clone(), Some(Arc::clone(&shape))),
        Err(Failure::InvalidSnapshot)
    ));
    let selected = Source {
        area: Some(shape.bounds()),
        ..source()
    };
    let foreign = Image::new(3, 2, crate::image::WHITE).unwrap();
    assert!(matches!(
        Snapshot::new(selected, foreign, Some(shape)),
        Err(Failure::InvalidSnapshot)
    ));
}

#[test]
fn cancellation_checks_the_grayscale_and_provider_boundaries() {
    let job = Job {
        request: RequestId(Arc::new(())),
        snapshot: snapshot(source()),
        cancel: Cancellation::default(),
        decode: empty_decoder,
    };
    job.cancel.cancel();
    assert!(matches!(decode(job), Err(Failure::Cancelled)));

    fn cancelled_provider(_: &GrayImage, cancel: &Cancellation) -> Answer {
        cancel.cancel();
        Ok(vec![Code::Text("late answer".into())])
    }
    let job = Job {
        request: RequestId(Arc::new(())),
        snapshot: snapshot(source()),
        cancel: Cancellation::default(),
        decode: cancelled_provider,
    };
    assert!(matches!(decode(job), Err(Failure::Cancelled)));
}

#[test]
fn only_one_worker_runs_and_only_the_latest_explicit_snapshot_waits() {
    let (mut review, held) = held();
    let first = review.request(snapshot(source()));
    let first_cancel = held.borrow()[0].0.cancel.clone();
    let second = review.request(snapshot(source()));
    let last = review.request(snapshot(source()));
    assert_ne!(first, second);
    assert_ne!(second, last);
    assert!(first_cancel.is_cancelled());
    assert_eq!(held.borrow().len(), 1);
    assert!(matches!(review.state(), State::Pending { request, .. } if *request == last));
    let old = complete(&held, Ok(vec![Code::Text("obsolete".into())]));
    assert_eq!(old.request, first);
    review.poll(source());
    assert_eq!(held.borrow().len(), 1);
    assert_eq!(held.borrow()[0].0.request, last);
    assert!(matches!(review.state(), State::Loading { request, .. } if *request == last));
    complete(&held, Ok(vec![Code::Text("latest".into())]));
    review.poll(source());
    let target = results(&review).copy_target(0).unwrap();
    assert_eq!(review.text_for_copy(&target, source()), Some("latest"));
    assert!(!review.needs_poll());
}

#[test]
fn copy_preserves_complete_inert_text_and_targets_the_exact_result_and_code() {
    let (mut review, held) = held();
    review.request(snapshot(source()));
    let text = format!(
        "https://example.invalid/?x=1&y=2\n\0\u{202e}{}🦋",
        "unchanged  ".repeat(600)
    );
    complete(
        &held,
        Ok(vec![
            Code::Text(text.clone()),
            Code::Unreadable,
            Code::Text(String::new()),
        ]),
    );
    review.poll(source());
    assert!(matches!(review.state(), State::Multiple(_)));
    assert_eq!(results(&review).codes().len(), 3);
    let target = results(&review).copy_target(0).unwrap();
    let empty = results(&review).copy_target(2).unwrap();
    assert!(results(&review).copy_target(1).is_none());
    assert!(results(&review).copy_target(3).is_none());
    assert_eq!(review.text_for_copy(&target, source()), Some(text.as_str()));
    assert_eq!(review.text_for_copy(&empty, source()), Some(""));

    for changed in [
        Source {
            context: 8,
            ..source()
        },
        Source {
            revision: 4,
            ..source()
        },
        Source {
            selection: 12,
            ..source()
        },
        Source {
            area: Some(Rect::new(0, 0, 1, 1)),
            ..source()
        },
    ] {
        assert!(review.text_for_copy(&target, changed).is_none());
    }

    review.request(snapshot(source()));
    assert!(review.text_for_copy(&target, source()).is_none());
    complete(&held, Ok(vec![Code::Text("replacement".into())]));
    review.poll(source());
    assert!(review.text_for_copy(&target, source()).is_none());
    let fresh = results(&review).copy_target(0).unwrap();
    assert_eq!(review.text_for_copy(&fresh, source()), Some("replacement"));
    review.cancel();
    assert!(review.text_for_copy(&fresh, source()).is_none());
}

#[test]
fn source_change_discards_pending_work_and_never_installs_a_late_reply() {
    let (mut review, held) = held();
    review.request(snapshot(source()));
    review.request(snapshot(source()));
    let next = Source {
        revision: 4,
        ..source()
    };
    review.observe_source(next);
    assert_eq!(review.state(), &State::Idle);
    assert!(
        review.needs_poll(),
        "the one running worker still owns admission"
    );
    complete(&held, Ok(vec![Code::Text("old picture".into())]));
    review.poll(next);
    assert_eq!(review.state(), &State::Idle);
    assert!(
        held.borrow().is_empty(),
        "the pending snapshot was discarded"
    );
    assert!(!review.needs_poll());

    review.request(snapshot(source()));
    complete(&held, Ok(vec![Code::Text("already arrived".into())]));
    review.poll(next);
    assert_eq!(
        review.state(),
        &State::Idle,
        "poll also enforces the source fence"
    );
}

#[test]
fn cancel_and_drop_retire_the_request_without_waiting_or_replaying_pending_work() {
    let (mut review, held) = held();
    review.request(snapshot(source()));
    let active_cancel = held.borrow()[0].0.cancel.clone();
    review.request(snapshot(source()));
    review.cancel();
    assert!(active_cancel.is_cancelled());
    assert_eq!(review.state(), &State::Cancelled);
    complete(&held, Ok(vec![Code::Text("cancelled".into())]));
    review.poll(source());
    assert_eq!(review.state(), &State::Cancelled);
    assert!(!review.needs_poll());
    assert!(held.borrow().is_empty());

    review.request(snapshot(source()));
    let cancel = held.borrow()[0].0.cancel.clone();
    drop(review);
    assert!(cancel.is_cancelled());
    let (_, send) = held.borrow_mut().remove(0);
    assert!(
        send.send(Ok(Vec::new())).is_err(),
        "drop disconnected the receiver"
    );
}

#[test]
fn no_code_unreadable_payload_provider_failure_and_worker_loss_are_distinct() {
    let (mut review, held) = held();
    review.request(snapshot(source()));
    complete(&held, Ok(Vec::new()));
    review.poll(source());
    assert!(matches!(review.state(), State::NoneFound { .. }));
    review.request(snapshot(source()));
    complete(&held, Ok(vec![Code::Unreadable]));
    review.poll(source());
    assert!(matches!(review.state(), State::Single(_)));
    assert_eq!(results(&review).codes(), &[Code::Unreadable]);
    assert!(results(&review).copy_target(0).is_none());

    for reason in [
        Failure::NoMemory,
        Failure::Provider("controlled decoder refusal".into()),
    ] {
        review.request(snapshot(source()));
        complete(&held, Err(reason.clone()));
        review.poll(source());
        assert_eq!(
            review.state(),
            &State::Failed {
                source: source(),
                reason
            }
        );
    }
    review.request(snapshot(source()));
    held.borrow_mut().clear();
    review.poll(source());
    assert_eq!(
        review.state(),
        &State::Failed {
            source: source(),
            reason: Failure::WorkerStopped
        }
    );
}

#[test]
fn a_read_needing_more_memory_than_is_free_fails_as_a_shortage_of_memory() {
    use seeddesk_app_media::picture::memory::with_free;
    // Twelve megabytes of grayscale: asked about before it is allocated.
    let image = with_free(Some(GIB), || Image::new(4_000, 3_000, crate::image::WHITE)).unwrap();
    let mut review = Review::new(empty_decoder);
    with_free(Some(1 << 20), || {
        review.request(Snapshot::new(source(), image.clone(), None).unwrap());
        review.poll(source());
    });
    assert_eq!(
        review.state(),
        &State::Failed {
            source: source(),
            reason: Failure::NoMemory
        }
    );
    with_free(Some(GIB), || {
        review.request(Snapshot::new(source(), image, None).unwrap());
        review.poll(source());
    });
    assert!(matches!(review.state(), State::NoneFound { .. }));
}
