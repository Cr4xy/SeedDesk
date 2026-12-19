//! Correlation only for generation-local retained-input consumers. This number
//! carries no input evidence or permission; the broker's opaque reference does.
use std::cell::Cell;

thread_local! { static NEXT_REQUEST: Cell<u64> = const { Cell::new(0) }; }

pub(super) fn allocate_request() -> Option<u64> {
    NEXT_REQUEST.with(|next| {
        let request = next.get().checked_add(1)?;
        next.set(request);
        Some(request)
    })
}
