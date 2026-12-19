//! Window-side session persistence bridging [`crate::recovery`] with the shared recovery writer
//! ([`Copies`]) and background orphan lookup ([`Found`]). Copies are written only on window close
//! or session end so restored windows match how they were closed.

use std::path::PathBuf;
use std::sync::mpsc;

use seeddesk_app_documents::document::recovery::{self, Autosave, Description, Orphan};
use seeddesk_app_window::shell::{Desk, WindowId};

use crate::app::{Answered, App, Noticed, Standing, Unwritten};
use crate::recovery::{
    decode, encode, Keeper, Receipt, Refusal, Retiring, Session, Store, Verdict,
};

const DIRECTORY: &str = "seeddesk-calculator";

/// Copies written by the shared recovery writer, one at a time, each answered
/// with a receipt for exactly that copy.
pub struct Copies {
    pub autosave: Autosave,
}

impl Store for Copies {
    type Ticket = recovery::StoreTicket;

    fn submit(&mut self, session: Session) -> Self::Ticket {
        let description = Description::now(crate::locale::text("Calculations"), None);
        // Encoded on the writer's thread. A copy superseded before it is
        // written is let go of by the retirement worker, never the window.
        let session = Retiring::new(session);
        self.autosave
            .store_ticketed(description, move || Ok(encode(&session)))
    }

    fn receipt(&self, ticket: Self::Ticket) -> Receipt {
        match self.autosave.receipt(&ticket) {
            recovery::Receipt::Pending => Receipt::Pending,
            recovery::Receipt::Stored => Receipt::Stored,
            recovery::Receipt::Failed(reason) => Receipt::Failed(reason),
            recovery::Receipt::Superseded => Receipt::Superseded,
        }
    }

    fn clear(&mut self) {
        self.autosave.clear();
    }
}

struct Kept {
    orphan: Orphan,
    session: Retiring<Session>,
}

pub struct Found {
    looking: Option<mpsc::Receiver<(Vec<Kept>, Vec<String>)>>,
    notices: Vec<String>,
    again: Option<(PathBuf, std::sync::Arc<dyn Fn() + Send + Sync>)>,
}

impl Found {
    pub const fn none() -> Self {
        Self {
            looking: None,
            notices: Vec::new(),
            again: None,
        }
    }

    /// Scans for prior session copies off-thread via [`recovery::orphans_with_notices`] and invokes
    /// `wake` when done. Claimed copies are held exclusively so concurrent windows never restore
    /// the same copy; unreadable copies stay on disk and emit notices.
    pub fn look(directory: Option<PathBuf>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let mut found = Self::none();
        if let Some(directory) = directory {
            found.again = Some((directory, std::sync::Arc::new(wake)));
            found.look_again();
        }
        found
    }

    pub fn look_again(&mut self) {
        let Some((directory, wake)) = self.again.clone() else {
            return;
        };
        let (send, receive) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("calculator-recovery".to_owned())
            .spawn(move || {
                let recovery::Found {
                    orphans,
                    mut notices,
                } = recovery::orphans_with_notices(&directory);
                let kept = orphans
                    .into_iter()
                    .filter_map(|orphan| match decode(&orphan.bytes) {
                        Ok(session) => Some(Kept {
                            orphan,
                            session: Retiring::new(session),
                        }),
                        Err(refusal) => {
                            // Left where it is, for a Calculator that reads it.
                            notices.push(match refusal {
                                Refusal::Newer(_) => {
                                    crate::locale::text("A newer Calculator kept it.").to_owned()
                                }
                                Refusal::Unreadable => crate::locale::text(
                                    "It does not read back as Calculator's work.",
                                )
                                .to_owned(),
                            });
                            orphan.keep_for_later();
                            None
                        }
                    })
                    .collect();
                let _ = send.send((kept, notices));
                wake();
            });
        match started {
            Ok(_) => self.looking = Some(receive),
            Err(trouble) => self.notices.push(trouble.to_string()),
        }
    }

    /// Consumes finished lookup results: if the window is still empty, returns the newest copy and
    /// releases the rest for other windows; if the user already typed, leaves all copies untouched.
    /// Surfaces failure notices one at a time once no standing prompt is active.
    fn take(&mut self, app: &mut App) -> Option<Kept> {
        let mut restored = None;
        if let Some(looking) = &self.looking {
            match looking.try_recv() {
                Ok((mut kept, notices)) => {
                    self.looking = None;
                    self.notices.extend(notices);
                    // Found oldest first. Dropping a claim leaves its copy
                    // where it is.
                    if app.session().is_empty() {
                        restored = kept.pop();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => self.looking = None,
            }
        }
        if app.standing.is_none() {
            if let Some(reason) = self.notices.pop() {
                app.ask(Standing::notice(&reason));
            }
        }
        restored
    }
}

pub struct Recovery {
    keeper: Option<Keeper<Copies>>,
    found: Found,
    /// The window a close is waiting for its copy in.
    closing: Option<WindowId>,
}

impl Recovery {
    pub fn of_app(wake: impl Fn() + Clone + Send + Sync + 'static) -> Self {
        Self::in_directory(recovery::directory_of_app(DIRECTORY), wake)
    }

    pub fn in_directory(
        directory: Option<PathBuf>,
        wake: impl Fn() + Clone + Send + Sync + 'static,
    ) -> Self {
        let mut autosave = Autosave::in_directory(directory.clone());
        let receipt = wake.clone();
        autosave.wake_with(std::sync::Arc::new(receipt));
        Self {
            keeper: Some(Keeper::new(Copies { autosave })),
            found: Found::look(directory, wake),
            closing: None,
        }
    }

    /// Let the writer finish and end, as the process's exit would, so the
    /// next window's look finds what it kept.
    #[cfg(test)]
    fn finish_for_test(&mut self) {
        if let Some(keeper) = &mut self.keeper {
            keeper.store.autosave.finish_for_test();
        }
    }

    #[cfg(test)]
    pub const fn none() -> Self {
        Self {
            keeper: None,
            found: Found::none(),
            closing: None,
        }
    }

    pub fn close_requested(
        &mut self,
        app: &mut App,
        desk: &mut Desk<crate::Calculator>,
        window: WindowId,
    ) {
        let Some(keeper) = &mut self.keeper else {
            desk.close(window);
            return;
        };
        match keeper.close_requested(app.session_revision(), || app.session()) {
            Verdict::Close => desk.close(window),
            Verdict::Stay => {
                self.closing = Some(window);
                app.dirty = true;
            }
        }
    }

    /// See what came back: copies found, a copy written. Answers whether
    /// anything on show changed.
    pub fn poll(&mut self, app: &mut App, desk: &mut Desk<crate::Calculator>) -> bool {
        let had = app.standing.is_some();
        let mut changed = self.restore_found(app);
        changed |= had != app.standing.is_some();
        let Some(keeper) = &mut self.keeper else {
            return changed;
        };
        let (verdict, moved) = keeper.poll(app.session_revision());
        changed |= moved;
        match verdict {
            Verdict::Close => {
                if let Some(window) = self.closing.take() {
                    desk.close(window);
                }
            }
            Verdict::Stay => {
                if let crate::recovery::Closing::Failed(reason) = keeper.closing() {
                    if moved {
                        app.ask(Standing::unwritten(reason));
                    }
                }
            }
        }
        changed
    }

    /// Bring back the copy found for a window with nothing in it yet, taking
    /// over its place, so the window's next close writes over that very
    /// copy and no other is left behind. Answers whether one came back.
    fn restore_found(&mut self, app: &mut App) -> bool {
        let Some(kept) = self.found.take(app) else {
            return false;
        };
        let (slot, _, _) = kept.orphan.adopt();
        if let Some(keeper) = &mut self.keeper {
            keeper.store.autosave.resume(slot);
        }
        app.adopt(kept.session.take());
        true
    }

    pub fn answered(
        &mut self,
        app: &mut App,
        desk: &mut Desk<crate::Calculator>,
        answer: Answered,
    ) {
        match answer {
            Answered::Noticed(Noticed::Dismiss) => {
                self.restore_found(app);
            }
            Answered::Noticed(Noticed::LookAgain) => {
                self.found.look_again();
                self.restore_found(app);
            }
            Answered::Unwritten(choice) => {
                if let Some(keeper) = &mut self.keeper {
                    keeper.dismiss();
                }
                let window = self.closing.take();
                if let (Unwritten::TryAgain, Some(window)) = (choice, window) {
                    self.close_requested(app, desk, window);
                }
            }
        }
    }

    /// The session is ending without a close the window could hold up, such
    /// as logging out: hand over a copy of what is there, as best it can be,
    /// without waiting for it here.
    pub fn session_ending(&mut self, app: &App) {
        if let Some(keeper) = &mut self.keeper {
            keeper.session_ending(app.session_revision(), || app.session());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;

    use seeddesk_app_documents::document::recovery::{orphans, Description, Slot};
    use seeddesk_app_storage::test_support as storage_test;
    use seeddesk_app_widgets::keys::Key as Pressed;
    use seeddesk_app_window::shell::{test::TestWindow, Window};

    use super::Recovery;
    use crate::app::{type_in, App, Key, Standing};
    use crate::recovery::{decode, encode};
    use crate::test_support::{enter, plain_app, test_window_with, wake_channel};
    use crate::Calculator;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            Self(storage_test::scratch_directory("calculator-recovery", name))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            storage_test::remove_scratch(&self.0);
        }
    }

    /// Creates a `Recovery` in `directory` with a wake channel, waiting for the initial orphan scan
    /// to finish so restore happens on the window's first turn.
    fn keeping(directory: &Path) -> (Recovery, mpsc::Receiver<()>) {
        // Claims an earlier window let go of are released by the shared
        // retirement worker; a look sees them only once that is done.
        settled();
        let (wake, woken) = wake_channel();
        let recovery = Recovery::in_directory(Some(directory.to_owned()), wake);
        woken.recv().expect("the look for earlier copies finishes");
        (recovery, woken)
    }

    fn window(recovery: Recovery, typed: impl FnOnce(&mut App)) -> TestWindow<Calculator> {
        let mut app = plain_app("");
        typed(&mut app);
        test_window_with(app, Window::new("Calculator", 800, 620), recovery)
    }

    fn open_recovered(
        directory: &Path,
        typed: impl FnOnce(&mut App),
    ) -> (TestWindow<Calculator>, mpsc::Receiver<()>) {
        let (recovery, woken) = keeping(directory);
        let mut win = window(recovery, typed);
        win.turn();
        (win, woken)
    }

    fn settled() {
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
    }

    fn left(directory: &Path) -> Vec<seeddesk_app_documents::document::recovery::Orphan> {
        settled();
        orphans(directory, 0)
    }

    fn until(
        window: &mut TestWindow<Calculator>,
        woken: &mpsc::Receiver<()>,
        done: impl Fn(&TestWindow<Calculator>) -> bool,
    ) {
        for _ in 0..16 {
            if done(window) {
                return;
            }
            woken.recv().expect("the writer answers");
            window.turn();
        }
        panic!("the window never got there");
    }

    #[test]
    fn a_closed_window_comes_back_whole_in_the_next_one_without_a_question() {
        let directory = Scratch::new("closed-and-recovered");
        let (recovery, _woken) = keeping(&directory.0);
        let mut first = window(recovery, |app| {
            enter(app, "10");
            enter(app, "a = ANS*2");
            type_in(app, "a + ");
        });
        let kept = first.app().app.session();
        // The definition captures the earlier ANS of ten; entering its
        // numeric answer then makes twenty the session's current ANS.
        assert_eq!(kept.last_answer, Some(20.0));
        let id = first.window();
        // Keep request dispatch and receipt polling separate: the writer
        // may finish before ask_to_close's automatic turn polls the app.
        first.ask_to_close_in_dispatch();
        assert!(first.is_open(id), "it waits for the copy");
        first.app_mut().recovery.finish_for_test();
        assert!(first.is_open(id), "the receipt has not been polled yet");
        first.turn();
        assert!(!first.is_open(id), "the completed copy lets it close");
        drop(first);

        let (next, _woken) = open_recovered(&directory.0, |_| {});
        let app = &next.app().app;
        assert!(app.standing.is_none(), "nothing is asked");
        assert_eq!(app.line.text(), "a + ");
        assert_eq!(app.history.len(), 2);
        assert_eq!(app.last_answer, Some(20.0));
        assert_eq!(app.definitions.len(), 1);
        assert_eq!(app.session(), kept, "the complete kept session comes back");
        // The window took the copy's place: while it is open, no copy is
        // left for another Calculator to find.
        assert!(left(&directory.0).is_empty());
    }

    #[test]
    fn a_brought_back_window_emptied_and_closed_leaves_nothing() {
        let directory = Scratch::new("brought-back-and-emptied");
        kept_copy(&directory.0, "1+2");
        let (mut window, _woken) = open_recovered(&directory.0, |_| {});
        assert_eq!(window.app().app.line.text(), "1+2");
        window.app_mut().app.key(Key::Escape);
        assert!(window.app().app.session().is_empty());
        let id = window.window();
        window.ask_to_close();
        assert!(!window.is_open(id), "nothing to keep closes at once");
        drop(window);
        assert!(left(&directory.0).is_empty(), "the copy is gone");
    }

    #[test]
    fn the_newest_of_several_copies_comes_back_and_the_others_stay() {
        let directory = Scratch::new("several");
        kept_copy(&directory.0, "1+2");
        kept_copy(&directory.0, "3+4");
        let (window, _woken) = open_recovered(&directory.0, |_| {});
        assert!(window.app().app.standing.is_none(), "nothing is asked");
        assert_eq!(window.app().app.line.text(), "3+4");
        let others = left(&directory.0);
        assert_eq!(others.len(), 1, "the older copy stays");
        assert_eq!(&*decode(&others[0].bytes).unwrap().line, "1+2");
    }

    #[test]
    fn a_window_with_nothing_in_it_closes_at_once_and_keeps_nothing() {
        let directory = Scratch::new("nothing-to-keep");
        let (recovery, _woken) = keeping(&directory.0);
        let mut window = window(recovery, |_| {});
        let id = window.window();
        window.ask_to_close();
        assert!(!window.is_open(id));
        assert!(left(&directory.0).is_empty());
    }

    #[test]
    fn a_copy_that_cannot_be_written_keeps_the_window_open_and_says_so() {
        let directory = Scratch::new("unwritable");
        // A file where the folder of copies would be: nothing can be kept.
        let blocked = directory.0.join("copies");
        seeddesk_app_storage::saved::write_whole(
            &blocked,
            b"",
            seeddesk_app_storage::saved::Format::unversioned(0),
        )
        .unwrap();
        let (wake, woken) = wake_channel();
        let recovery = Recovery::in_directory(Some(blocked), wake);
        woken.recv().expect("the look finishes");
        let mut window = window(recovery, |app| type_in(app, "6*7"));
        let id = window.window();
        window.ask_to_close();
        until(&mut window, &woken, |window| {
            matches!(window.app().app.standing, Some(Standing::Unwritten(_)))
        });
        assert!(window.is_open(id));
        // Keep open is the cancelling answer; the window and its line stay.
        window.press_key(Pressed::Escape);
        assert!(window.app().app.standing.is_none());
        assert!(window.is_open(id));
        assert_eq!(window.app().app.line.text(), "6*7");
    }

    fn kept_copy(directory: &Path, line: &str) {
        let app = plain_app(line);
        let mut slot = Slot::claim(directory).expect("a place for the copy");
        slot.store(
            &Description::now("Calculations", None),
            &encode(&app.session()),
        )
        .expect("the copy is written");
    }

    #[test]
    fn a_copy_that_does_not_read_back_is_said_and_a_readable_one_still_comes_back() {
        let directory = Scratch::new("unreadable");
        kept_copy(&directory.0, "1+2");
        let mut slot = Slot::claim(&directory.0).expect("a place for the copy");
        slot.store(&Description::now("Calculations", None), b"not a session")
            .expect("the copy is written");
        drop(slot);
        let (mut window, woken) = open_recovered(&directory.0, |_| {});
        assert_eq!(window.app().app.line.text(), "1+2", "the readable one");
        assert!(matches!(
            window.app().app.standing,
            Some(Standing::Notice(_))
        ));
        // Look again: the same copy, said again. The unreadable copy's claim
        // is let go of by the retirement worker before the second look.
        settled();
        window.press_key(Pressed::Enter);
        woken.recv().expect("the second look finishes");
        window.turn();
        assert!(matches!(
            window.app().app.standing,
            Some(Standing::Notice(_))
        ));
        window.press_key(Pressed::Escape);
        assert!(window.app().app.standing.is_none());
        assert_eq!(window.app().app.line.text(), "1+2");
        // The brought-back copy belongs to this window now. Only the
        // unreadable one is abandoned while the window remains open.
        let abandoned = left(&directory.0);
        assert_eq!(abandoned.len(), 1, "the unreadable copy is left");
        assert!(decode(&abandoned[0].bytes).is_err());
        drop(abandoned);
        drop(window);
        // The window keeps the copy's place, so a window that ends without a
        // close it could hold up still leaves its work behind.
        let abandoned = left(&directory.0);
        assert_eq!(abandoned.len(), 2, "both copies outlive the window");
        let readable: Vec<_> = abandoned
            .iter()
            .filter_map(|copy| decode(&copy.bytes).ok())
            .collect();
        assert_eq!(readable.len(), 1);
        assert_eq!(&*readable[0].line, "1+2");
    }

    #[test]
    fn work_typed_before_earlier_copies_are_found_is_never_replaced() {
        let directory = Scratch::new("typed-first");
        kept_copy(&directory.0, "1+2");
        let (window, _woken) = open_recovered(&directory.0, |app| type_in(app, "5"));
        assert!(window.app().app.standing.is_none(), "nothing comes back");
        assert_eq!(window.app().app.line.text(), "5");
        drop(window);
        assert_eq!(left(&directory.0).len(), 1, "the copy is left");
    }
}
