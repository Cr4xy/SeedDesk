//! Drains bounded background cleanup via `finish_drains` only after all windows close. Higher
//! crates (e.g. documents' closed writers) register callbacks with `finish_on_exit` so the shell
//! waits for them without depending upward on those crates.
use std::sync::Mutex;
static READER_DRAINS: Mutex<Vec<crate::saved::ReadTask<()>>> = Mutex::new(Vec::new());
static EXIT_DRAINS: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Have [`finish_drains`] also run `finish`, before the reader cleanup this
/// crate holds itself. Adding the same function again changes nothing; it
/// stays added for every later exit path in the process.
pub fn finish_on_exit(finish: fn()) {
    let mut finishers = EXIT_DRAINS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !finishers
        .iter()
        .any(|added| std::ptr::fn_addr_eq(*added, finish))
    {
        finishers.push(finish);
    }
}

pub fn finish_after_windows(task: crate::saved::ReadTask<()>) {
    retain_reader(task);
}

pub fn retain_reader(task: crate::saved::ReadTask<()>) {
    let mut drains = READER_DRAINS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    drains.retain(|task| task.poll().is_none());
    drains.push(task);
}

/// Wait for every finite cleanup retained for the process's exit: each one
/// added with [`finish_on_exit`], in the order added, then the readers.
/// Call it only after every window has gone, never from a window handler.
pub fn finish_drains() {
    let finishers = EXIT_DRAINS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for finish in finishers {
        finish();
    }
    finish_reader_drains();
}

pub fn finish_reader_drains() {
    for task in std::mem::take(
        &mut *READER_DRAINS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    ) {
        let _ = task.finish();
    }
}
