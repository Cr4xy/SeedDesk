//! Wakes the window's single calloop event loop via `Ping` when a page's background service thread
//! posts an answer, so a slow bus never blocks frames or requires timer polling.

use std::sync::OnceLock;

use seeddesk_app_window::shell::calloop::ping::Ping;

static BELL: OnceLock<Ping> = OnceLock::new();

pub fn install(ping: Ping) {
    let _ = BELL.set(ping);
}

/// Wake the window's loop. Harmless before the loop exists, and in tests.
pub fn ring() {
    if let Some(bell) = BELL.get() {
        bell.ping();
    }
}
