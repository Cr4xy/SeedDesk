//! One worker owns Notepad's store in FIFO order (text before record, close after protection, new
//! tab index after closes) so windows never block on storage or locks.
//! Nothing counts as stored until its outcome arrives; closing windows await needed outcomes while
//! remaining responsive.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use crate::document::LineEnding;
use crate::store::{
    DiskSignature, DisposalAccess, LibraryReader, Protected, Protection, Record, Recovery,
    SaveClaim, Store, WeakClaim,
};

#[derive(Debug)]
pub enum Command {
    Protect(Protection),
    Update(Record),
    Close(Record, bool),
    Reorder(Vec<String>),
    SetWrap(bool),
    CreateLocal,
    Reopen(String),
    OpenFile(OpenFile),
    WriteRecovery(Recovery),
    ForgetDisposedClaim(String),
    Release,
}

/// A file read on a worker, to become a tab once its text is stored.
#[derive(Debug)]
pub struct OpenFile {
    pub path: PathBuf,
    pub signature: DiskSignature,
    pub ending: LineEnding,
    pub encoding: crate::representation::Encoding,
    pub text: Arc<str>,
}

#[derive(Debug)]
pub enum Outcome {
    Done(crate::store::Result<()>),
    Protected(Protected),
    Created(crate::store::Result<Record>),
    Opened(crate::store::Result<(Record, Option<crate::messages::Notice>)>),
}

fn execute(store: &mut Store, command: Command) -> Outcome {
    match command {
        Command::Protect(protection) => Outcome::Protected(store.protect(&protection)),
        Command::Update(record) => Outcome::Done(store.update(&record)),
        Command::Close(record, discard) => Outcome::Done(if discard {
            store.discard(&record)
        } else {
            store.close(&record)
        }),
        Command::Reorder(ids) => Outcome::Done(store.reorder(&ids)),
        Command::SetWrap(wrap) => Outcome::Done(store.set_wrap(wrap)),
        Command::CreateLocal => Outcome::Created(store.create_local()),
        Command::Reopen(id) => Outcome::Created(store.reopen(&id)),
        Command::OpenFile(file) => Outcome::Opened(store.open_file(
            &file.path,
            file.signature,
            file.ending,
            file.encoding,
            &file.text,
        )),
        Command::WriteRecovery(saved) => Outcome::Done(store.write_recovery(&saved)),
        Command::ForgetDisposedClaim(id) => Outcome::Done(store.forget_disposed_claim(&id)),
        Command::Release => {
            store.release();
            Outcome::Done(Ok(()))
        }
    }
}

pub struct Persistence {
    lane: Lane,
    next: u64,
    waiting: usize,
    reader: Store,
    unkept: bool,
    claim: WeakClaim,
}

enum Lane {
    Worker(Arc<Shared>),
    /// The store itself, run where commands are submitted. A store kept in
    /// memory alone never waits; tests run a store this way to choose when
    /// each command happens.
    Inline {
        store: Box<Store>,
        queued: VecDeque<(u64, Command)>,
        done: VecDeque<(u64, Outcome)>,
        manual: bool,
    },
}

type Wake = Box<dyn Fn() + Send>;

struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
    wake: Mutex<Option<Wake>>,
}

impl Shared {
    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn wake(&self) -> std::sync::MutexGuard<'_, Option<Wake>> {
        self.wake.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Queue {
    jobs: VecDeque<(u64, Command)>,
    done: VecDeque<(u64, Outcome)>,
    closing: bool,
}

impl Persistence {
    /// Spawns a store worker tracked by `workers` so closing work finishes after window drop;
    /// in-memory/test stores (`None`) run inline without waiting.
    /// If worker startup fails, drops `store` unchanged to release its claim instead of running on
    /// the window thread.
    pub fn new(
        store: Store,
        workers: Option<&seeddesk_app_storage::owned_work::RunWorkers>,
    ) -> Result<Self, crate::messages::Notice> {
        let reader = store.reader();
        let unkept = store.is_unkept();
        let claim = store.weak_claim();
        let lane = match workers.filter(|_| !unkept) {
            Some(workers) => {
                let shared = Arc::new(Shared {
                    queue: Mutex::new(Queue {
                        jobs: VecDeque::new(),
                        done: VecDeque::new(),
                        closing: false,
                    }),
                    changed: Condvar::new(),
                    wake: Mutex::new(None),
                });
                let running = shared.clone();
                let started = workers.spawn("notepad-store", move || run(&running, store));
                match started {
                    Ok(_) => Lane::Worker(shared),
                    Err(error) => {
                        return Err(crate::messages::notice_arg(
                            "Notepad could not start the worker that keeps its tabs: {error}. Your tabs are kept; open Notepad again.",
                            "error",
                            error,
                            "Notepad could not start the worker that keeps its tabs. Your tabs are kept; open Notepad again.",
                        ));
                    }
                }
            }
            None => Lane::inline(store),
        };
        Ok(Self {
            lane,
            next: 0,
            waiting: 0,
            reader,
            unkept,
            claim,
        })
    }

    /// Run `wake` on the worker whenever an outcome is ready, so the window
    /// takes it at once rather than at its next beat.
    pub fn set_wake(&self, wake: impl Fn() + Send + 'static) {
        if let Lane::Worker(shared) = &self.lane {
            *shared.wake() = Some(Box::new(wake));
        }
    }

    /// How many commands the store was ever given.
    #[cfg(test)]
    pub fn submitted(&self) -> u64 {
        self.next
    }

    pub fn submit(&mut self, command: Command) -> u64 {
        self.next = self.next.wrapping_add(1);
        let ticket = self.next;
        self.waiting += 1;
        match &mut self.lane {
            Lane::Worker(shared) => {
                shared.queue().jobs.push_back((ticket, command));
                shared.changed.notify_one();
            }
            Lane::Inline {
                store,
                queued,
                done,
                manual,
            } => {
                if *manual || !queued.is_empty() {
                    queued.push_back((ticket, command));
                } else {
                    done.push_back((ticket, execute(store, command)));
                }
            }
        }
        ticket
    }

    pub fn take(&mut self) -> Option<(u64, Outcome)> {
        let taken = match &mut self.lane {
            Lane::Worker(shared) => shared.queue().done.pop_front(),
            Lane::Inline { done, .. } => done.pop_front(),
        };
        if taken.is_some() {
            self.waiting -= 1;
        }
        taken
    }

    pub fn busy(&self) -> bool {
        self.waiting > 0
    }

    pub fn is_unkept(&self) -> bool {
        self.unkept
    }

    /// The claim a user-file save keeps alive until it finishes.
    pub fn save_claim(&self) -> SaveClaim {
        self.claim.save_claim()
    }

    pub fn library_reader(&self) -> LibraryReader {
        self.reader.library_reader()
    }

    pub fn reader(&self) -> Store {
        self.reader.reader()
    }

    /// The capability a note deletion worker needs; `mine` is the tabs this
    /// window shows.
    pub fn disposal_access(&self, mine: Vec<String>) -> DisposalAccess {
        self.claim.disposal_access(&self.reader, mine)
    }

    /// The store itself, for a window that keeps it in memory alone: there
    /// nothing waits, so its tabs may be made where they are asked for.
    pub fn memory_store(&mut self) -> Option<&mut Store> {
        match &mut self.lane {
            Lane::Inline { store, .. } if self.unkept => Some(store),
            Lane::Inline { .. } | Lane::Worker(_) => None,
        }
    }

    #[cfg(test)]
    pub fn manual_for_test(&mut self) {
        if let Lane::Inline { manual, .. } = &mut self.lane {
            *manual = true;
        }
    }

    #[cfg(test)]
    pub fn step_for_test(&mut self) -> bool {
        let Lane::Inline {
            store,
            queued,
            done,
            ..
        } = &mut self.lane
        else {
            panic!("a store on its own worker is not stepped");
        };
        let Some((ticket, command)) = queued.pop_front() else {
            return false;
        };
        done.push_back((ticket, execute(store, command)));
        true
    }

    #[cfg(test)]
    pub fn queued_for_test(&self) -> Vec<&Command> {
        match &self.lane {
            Lane::Inline { queued, .. } => queued.iter().map(|(_, command)| command).collect(),
            Lane::Worker(_) => Vec::new(),
        }
    }
}

impl Lane {
    fn inline(store: Store) -> Self {
        Self::Inline {
            store: Box::new(store),
            queued: VecDeque::new(),
            done: VecDeque::new(),
            manual: false,
        }
    }
}

impl Drop for Persistence {
    fn drop(&mut self) {
        // The worker finishes what was asked and then ends, releasing the
        // store's claim; the window never waits for it.
        if let Lane::Worker(shared) = &self.lane {
            shared.queue().closing = true;
            shared.changed.notify_one();
        }
    }
}

fn run(shared: &Shared, mut store: Store) {
    loop {
        let (ticket, command) = {
            let mut queue = shared.queue();
            loop {
                if let Some(job) = queue.jobs.pop_front() {
                    break job;
                }
                if queue.closing {
                    return;
                }
                queue = shared
                    .changed
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let outcome = execute(&mut store, command);
        shared.queue().done.push_back((ticket, outcome));
        if let Some(wake) = shared.wake().as_ref() {
            wake();
        }
    }
}

#[cfg(test)]
impl std::ops::Deref for Persistence {
    type Target = Store;
    fn deref(&self) -> &Store {
        match &self.lane {
            Lane::Inline { store, .. } => store,
            Lane::Worker(_) => panic!("a store on its own worker is not read directly"),
        }
    }
}

#[cfg(test)]
impl std::ops::DerefMut for Persistence {
    fn deref_mut(&mut self) -> &mut Store {
        match &mut self.lane {
            Lane::Inline { store, .. } => store,
            Lane::Worker(_) => panic!("a store on its own worker is not read directly"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, Outcome, Persistence};
    use crate::store::Store;
    use seeddesk_app_storage::owned_work::RunWorkers;

    #[test]
    fn the_store_worker_runs_commands_in_order_and_finishes_after_the_window() {
        let scratch = crate::app::ScratchStore::new("persistence-worker");
        let mut store = Store::open(scratch.root.clone()).unwrap();
        let tab = store.adopt().unwrap().remove(0);
        let workers = RunWorkers::default();
        let (woken, wakes) = std::sync::mpsc::channel();
        let mut persistence = Persistence::new(store, Some(&workers)).unwrap();
        persistence.set_wake(move || {
            let _ = woken.send(());
        });
        let first = persistence.submit(Command::CreateLocal);
        let second = persistence.submit(Command::SetWrap(true));
        let mut outcomes = Vec::new();
        while outcomes.len() < 2 {
            wakes.recv().unwrap();
            while let Some(outcome) = persistence.take() {
                outcomes.push(outcome);
            }
        }
        assert!(!persistence.busy());
        assert_eq!(outcomes[0].0, first);
        assert!(matches!(&outcomes[0].1, Outcome::Created(Ok(record)) if record.id != tab.id));
        assert_eq!(outcomes[1].0, second);
        assert!(matches!(outcomes[1].1, Outcome::Done(Ok(()))));
        persistence.submit(Command::Release);
        drop(persistence);
        workers.finish();
        let next = Store::open(scratch.root.clone()).unwrap();
        assert!(
            next.wrap(),
            "what was asked before the window closed was kept"
        );
    }

    #[test]
    fn a_manual_store_runs_nothing_until_stepped() {
        let scratch = crate::app::ScratchStore::new("persistence-manual");
        let store = Store::open(scratch.root.clone()).unwrap();
        let mut persistence = Persistence::new(store, None).unwrap();
        persistence.manual_for_test();
        persistence.submit(Command::SetWrap(true));
        assert!(persistence.busy());
        assert!(persistence.take().is_none());
        assert_eq!(persistence.queued_for_test().len(), 1);
        assert!(persistence.step_for_test());
        assert!(matches!(
            persistence.take(),
            Some((1, Outcome::Done(Ok(()))))
        ));
        assert!(!persistence.busy());
    }
}
