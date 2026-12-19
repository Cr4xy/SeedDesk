//! Offloads clipboard serialization of large lists (up to ~1M values) to a single worker thread via
//! intend_copy/offer_prepared so frames aren't blocked. Newer copies supersede unstarted or stale
//! ones, and closing the window signals the worker without waiting.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use seeddesk_app_ui::clipboard::{CopyIntent, PrepareFailure, PreparedContent};

use crate::analysis::Listed;

pub type Written = Result<PreparedContent, PrepareFailure>;

#[derive(Default)]
struct Mailbox {
    asked: Option<(u64, Listed)>,
    written: Option<(u64, Written)>,
    closed: bool,
}

struct Shared {
    mailbox: Mutex<Mailbox>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Copier {
    shared: Arc<Shared>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Whether the worker runs. It starts with the first list copied.
    started: bool,
    copies: u64,
    waiting: Option<(u64, CopyIntent)>,
}

impl Copier {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with(Some(Arc::new(wake)))
    }

    /// A copier that writes every list out on the window's own thread, as it
    /// is asked: a window under test, which turns no loop for a wake.
    #[cfg(test)]
    pub fn inline() -> Self {
        Self::with(None)
    }

    fn with(wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            shared: Arc::new(Shared {
                mailbox: Mutex::new(Mailbox::default()),
                changed: Condvar::new(),
            }),
            wake,
            started: false,
            copies: 0,
            waiting: None,
        }
    }

    /// Write `values` out for the copy `intent` began. What is ready at once
    /// — where there is no worker to hand it to — comes back now, to be
    /// offered; otherwise [`Copier::finished`] hands it over once written.
    pub fn begin(&mut self, intent: CopyIntent, values: Listed) -> Option<(CopyIntent, Written)> {
        self.copies = self.copies.wrapping_add(1);
        if !self.start() {
            self.waiting = None;
            return Some((intent, write(&values)));
        }
        self.waiting = Some((self.copies, intent));
        self.shared.lock().asked = Some((self.copies, values));
        self.shared.changed.notify_one();
        None
    }

    /// The copy the worker finished writing out, once it has, unless a
    /// newer copy took its place meanwhile.
    pub fn finished(&mut self) -> Option<(CopyIntent, Written)> {
        let (copy, written) = self.shared.lock().written.take()?;
        match self.waiting.take() {
            Some((waiting, intent)) if waiting == copy => Some((intent, written)),
            other => {
                self.waiting = other;
                None
            }
        }
    }

    /// Something else was put on the clipboard: a list still being written
    /// out is no longer wanted there.
    pub fn forget(&mut self) {
        self.waiting = None;
        self.shared.lock().asked = None;
    }

    fn start(&mut self) -> bool {
        if self.started {
            return true;
        }
        let Some(wake) = self.wake.clone() else {
            return false;
        };
        let shared = Arc::clone(&self.shared);
        self.started = std::thread::Builder::new()
            .name("calculator-copy".to_owned())
            .spawn(move || serve(&shared, &*wake))
            .is_ok();
        self.started
    }
}

impl Drop for Copier {
    fn drop(&mut self) {
        let mut mailbox = self.shared.lock();
        mailbox.closed = true;
        mailbox.asked = None;
        drop(mailbox);
        self.shared.changed.notify_one();
    }
}

fn serve(shared: &Shared, wake: &(dyn Fn() + Send + Sync)) {
    loop {
        let (copy, values) = {
            let mut mailbox = shared.lock();
            loop {
                if mailbox.closed {
                    return;
                }
                if let Some(asked) = mailbox.asked.take() {
                    break asked;
                }
                mailbox = shared
                    .changed
                    .wait(mailbox)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let written = catch_unwind(AssertUnwindSafe(|| write(&values)))
            .unwrap_or(Err(PrepareFailure::Unavailable));
        drop(values);
        let mut mailbox = shared.lock();
        if mailbox.closed {
            return;
        }
        mailbox.written = Some((copy, written));
        drop(mailbox);
        wake();
    }
}

fn write(values: &Listed) -> Written {
    PreparedContent::prepare_text(values.copied())
}

#[cfg(test)]
mod tests {
    use super::Copier;
    use crate::complex::Complex;
    use crate::test_support::wake_channel;
    use seeddesk_app_ui::clipboard::Clipboard;

    fn list(values: &[f64]) -> crate::analysis::Listed {
        values
            .iter()
            .copied()
            .map(Complex::real)
            .collect::<Vec<_>>()
            .into()
    }

    fn clipboard() -> Clipboard {
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(3);
        clipboard
    }

    #[test]
    fn a_list_is_written_out_by_the_worker_and_offered_for_its_own_copy() {
        let (wake, rung) = wake_channel();
        let mut copier = Copier::new(wake);
        let mut clipboard = clipboard();
        let intent = clipboard.intend_copy().unwrap();
        let values = list(&[1.0, 2.5]);
        let copied = values.copied();
        assert!(copier.begin(intent, values).is_none());
        rung.recv().expect("the worker wakes the window");
        let (intent, written) = copier.finished().expect("the copy asked for");
        let written = written.unwrap();
        assert_eq!(written.payload("text/plain"), Some(copied.as_bytes()));
        assert!(clipboard.offer_prepared(intent, written));
        assert!(copier.finished().is_none(), "one offer for one copy");
    }

    #[test]
    fn a_newer_copy_takes_the_place_of_one_still_being_written() {
        let (wake, rung) = wake_channel();
        let mut copier = Copier::new(wake);
        let mut clipboard = clipboard();
        let first = clipboard.intend_copy().unwrap();
        assert!(copier.begin(first, list(&[1.0])).is_none());
        let second = clipboard.intend_copy().unwrap();
        let values = list(&[2.0]);
        let copied = values.copied();
        assert!(copier.begin(second, values).is_none());
        // Whichever the worker wrote first, only the second is handed over.
        let (intent, written) = loop {
            rung.recv().expect("the worker wakes the window");
            if let Some((intent, written)) = copier.finished() {
                break (intent, written.unwrap());
            }
        };
        assert_eq!(written.payload("text/plain"), Some(copied.as_bytes()));
        assert!(clipboard.offer_prepared(intent, written));

        let late = clipboard.intend_copy().unwrap();
        assert!(copier.begin(late, list(&[3.0])).is_none());
        copier.forget();
        assert!(copier.finished().is_none(), "text copied since replaced it");
    }

    #[test]
    fn without_a_worker_a_list_is_written_out_at_once() {
        let mut copier = Copier::inline();
        let mut clipboard = clipboard();
        let intent = clipboard.intend_copy().unwrap();
        let (intent, written) = copier.begin(intent, list(&[4.0])).expect("written now");
        assert!(clipboard.offer_prepared(intent, written.unwrap()));
    }
}
