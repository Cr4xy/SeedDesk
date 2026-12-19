//! In-process event-loop wake signals for channel publications: the channel remains authoritative
//! while the signal coalesces bursts with no thread, queue, timer, or disk record.

use seeddesk_wait::{Signal, Wake};
use std::{io, sync::Arc};

static CHANGED: Signal = Signal::new();

pub fn subscribe() -> io::Result<Arc<Wake>> {
    CHANGED.subscribe()
}

pub fn notify() {
    CHANGED.notify();
}

#[path = "events/channel.rs"]
pub mod mpsc;
