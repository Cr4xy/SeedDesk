use super::*;
use std::cell::Cell;

const LIMITS: Limits = Limits {
    max_edge: 16,
    max_pixels: 256,
};

#[test]
fn never_cancelled_decode_preserves_pixels_and_genuine_errors() {
    let png = crate::png::encode(2, 1, &[255, 0, 0, 255, 0, 0, 255, 128]).unwrap();
    let decoded = decode_cancellable(&png, LIMITS, &|| false).unwrap();
    assert_eq!(decoded.pixels(), &[0xffff_0000, 0x8000_00ff]);
    assert_eq!(decoded, decode(&png, LIMITS).unwrap());
    for bytes in [b"not a picture".as_slice(), &png[..12]] {
        assert_eq!(
            decode_cancellable(bytes, LIMITS, &|| false),
            Err(CancellableError::Failed(decode(bytes, LIMITS).unwrap_err()))
        );
    }
}

#[test]
fn cancellation_is_observed_at_each_decode_stage_including_after_transform() {
    let png = crate::png::encode(1, 1, &[1, 2, 3, 255]).unwrap();
    // Before format work, before codec entry, after codec return, between
    // metadata and orientation, and after orientation before publication.
    for stop_at in 1..=5 {
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() == stop_at
        };
        assert_eq!(
            decode_cancellable(&png, LIMITS, &cancelled),
            Err(CancellableError::Cancelled),
            "checkpoint {stop_at}"
        );
        assert_eq!(checks.get(), stop_at);
    }
}

#[test]
fn cancellation_wins_when_an_opaque_decoder_returns_an_error() {
    let checks = Cell::new(0);
    let cancelled = || {
        checks.set(checks.get() + 1);
        checks.get() == 3
    };
    assert_eq!(
        decode_cancellable(b"\x89PNG\r\n\x1a\n", LIMITS, &cancelled),
        Err(CancellableError::Cancelled)
    );
    assert_eq!(checks.get(), 3);
}

#[test]
fn a_cancelled_stage_stays_cancelled_when_the_query_later_clears() {
    let query = Cell::new(true);
    let calls = Cell::new(0);
    let cancelled = || {
        calls.set(calls.get() + 1);
        query.get()
    };
    let check = ReadCheck::new(&cancelled);
    assert_eq!(
        check.check::<Unreadable>(),
        Err(CancellableError::Cancelled)
    );
    query.set(false);
    assert_eq!(
        check.finish::<(), _>(Err(Unreadable::Truncated)),
        Err(CancellableError::Cancelled)
    );
    assert_eq!(calls.get(), 1);
}
