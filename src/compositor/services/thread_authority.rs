//! Exact caller/thread authority for an already authenticated service relay.
//! The broker understands namespace names and process ownership, never the
//! service operation that will consume the proof or any scheduling priority.

use super::*;
use seeddesk_core::{desktop_service::thread_authority as wire, thread_facts};
use std::{os::fd::AsFd, thread::JoinHandle};

const MAX_AUTHORITIES: usize = 16;

struct Worker {
    end: OwnedFd,
    thread: JoinHandle<()>,
    active_desktop: bool,
}

#[derive(Default)]
pub(super) struct ThreadAuthorities {
    active: Vec<Worker>,
    retiring: Vec<Worker>,
}

impl ThreadAuthorities {
    pub(super) fn close_active_desktop(&mut self) {
        let mut keep = Vec::new();
        for worker in self.active.drain(..) {
            if worker.active_desktop {
                desktop_service::shutdown_call(&worker.end);
                self.retiring.push(worker);
            } else {
                keep.push(worker);
            }
        }
        self.active = keep;
        self.reap();
    }

    fn reap(&mut self) {
        for workers in [&mut self.active, &mut self.retiring] {
            let mut keep = Vec::new();
            for worker in workers.drain(..) {
                if worker.thread.is_finished() {
                    desktop_service::shutdown_call(&worker.end);
                    let _ = worker.thread.join();
                } else {
                    keep.push(worker);
                }
            }
            *workers = keep;
        }
    }
}

impl Drop for ThreadAuthorities {
    fn drop(&mut self) {
        // Runtime teardown runs after the broker event loop. First wake every
        // worker, then join all of them; no terminal cleanup is detached.
        for worker in self.active.iter().chain(&self.retiring) {
            desktop_service::shutdown_call(&worker.end);
        }
        for worker in self.active.drain(..).chain(self.retiring.drain(..)) {
            let _ = worker.thread.join();
        }
    }
}

struct Proofs<T> {
    next: u64,
    records: BTreeMap<u64, T>,
}
impl<T> Default for Proofs<T> {
    fn default() -> Self {
        Self {
            next: 0,
            records: BTreeMap::new(),
        }
    }
}
impl<T> Proofs<T> {
    fn retain(&mut self, mut live: impl FnMut(&T) -> bool) {
        self.records.retain(|_, target| live(target));
    }
    fn insert(&mut self, target: T, mut same: impl FnMut(&T, &T) -> bool) -> Option<u64> {
        if let Some((id, _)) = self
            .records
            .iter()
            .find(|(_, existing)| same(existing, &target))
        {
            return Some(*id);
        }
        if self.records.len() >= wire::MAX_PROOFS {
            return None;
        }
        let id = self.next.checked_add(1)?;
        self.next = id;
        self.records.insert(id, target);
        Some(id)
    }
}

struct Lease {
    connection: seeddesk_core::socket_end::EndOnDrop<OwnedFd>,
    uid: u32,
    authority: service_principals::ServiceCallerProof,
    caller_facts: thread_facts::Caller,
    proofs: Proofs<thread_facts::Thread>,
}

impl Lease {
    fn live(&mut self) -> bool {
        self.authority.revalidate()
            && thread_facts::validate_caller(Path::new("/proc"), self.uid, &self.caller_facts)
                .is_ok()
    }

    fn execute(&mut self, request: wire::Request) -> wire::Reply {
        if !self.live() {
            return wire::Reply::Denied {};
        }
        let authority = &mut self.authority;
        let reply = match request {
            wire::Request::ValidateSender {} => wire::Reply::Valid {},
            wire::Request::ResolveThread { process, thread } => {
                self.proofs.retain(|thread| {
                    thread_facts::validate_thread(
                        Path::new("/proc"),
                        self.uid,
                        &self.caller_facts,
                        thread,
                        |pid| authority.same_launch(pid),
                    )
                    .is_ok()
                });
                match thread_facts::resolve(
                    Path::new("/proc"),
                    self.uid,
                    &self.caller_facts,
                    process,
                    thread,
                    |pid| authority.same_launch(pid),
                ) {
                    Ok(proof) => {
                        let (process, thread) = proof.host_ids();
                        match self.proofs.insert(proof, thread_facts::Thread::same_target) {
                            Some(proof) => wire::Reply::Thread {
                                proof,
                                process,
                                thread,
                            },
                            None => wire::Reply::Unavailable {},
                        }
                    }
                    Err(_) => wire::Reply::Denied {},
                }
            }
            wire::Request::ValidateThread { proof } => {
                let thread = self.proofs.records.get(&proof);
                match thread {
                    Some(thread)
                        if thread_facts::validate_thread(
                            Path::new("/proc"),
                            self.uid,
                            &self.caller_facts,
                            thread,
                            |pid| authority.same_launch(pid),
                        )
                        .is_ok() =>
                    {
                        wire::Reply::Valid {}
                    }
                    _ => {
                        self.proofs.records.remove(&proof);
                        wire::Reply::Denied {}
                    }
                }
            }
        };
        if self.live() {
            reply
        } else {
            wire::Reply::Denied {}
        }
    }

    fn run(mut self) -> Result<()> {
        ensure!(self.live(), "caller authority ended before establishment");
        wire::send_reply(&self.connection, &wire::Reply::Ready {})?;
        loop {
            use seeddesk_wait::Interest::Readable;
            // Lifetimes are kernel events. An idle authority has no timer,
            // periodic /proc reads or work on the compositor's input thread.
            let mut descriptors = self
                .authority
                .handles()
                .into_iter()
                .map(|handle| (handle, Readable))
                .collect::<Vec<_>>();
            let connection_index = descriptors.len();
            descriptors.push((self.connection.as_fd(), Readable));
            let ready = seeddesk_wait::first_ready(&descriptors, &seeddesk_wait::Forever)?;
            if ready != Some(connection_index) {
                break;
            }
            drop(descriptors);
            let request = wire::receive_request(&self.connection)?;
            let reply = self.execute(request);
            wire::send_reply(&self.connection, &reply)?;
            if matches!(reply, wire::Reply::Denied {}) && !self.live() {
                break;
            }
        }
        Ok(())
    }
}

impl Runtime {
    /// Called only after the ordinary service admission authenticated the
    /// helper and caller against the broker's retained launch. Persistent
    /// principals are irrelevant: descendants can own instance-scoped threads.
    pub(super) fn establish_thread_authority(
        &mut self,
        call: IncomingServiceCall,
        identity: &ApplicationConnectionIdentity,
        origin: &DesktopServiceOrigin,
    ) {
        let result = self.prepare_thread_authority(&call, identity, origin);
        let Ok(authority) = result else {
            let _ = wire::send_reply(&call.connection, &wire::Reply::Denied {});
            desktop_service::shutdown_call(&call.connection);
            return;
        };
        self.thread_authorities.reap();
        if self.thread_authorities.active.len() + self.thread_authorities.retiring.len()
            >= MAX_AUTHORITIES
        {
            let _ = wire::send_reply(&call.connection, &wire::Reply::Unavailable {});
            desktop_service::shutdown_call(&call.connection);
            return;
        }
        let Ok(end) = call.connection.try_clone() else {
            desktop_service::shutdown_call(&call.connection);
            return;
        };
        let active_desktop = call.active_desktop;
        let uid = authority.uid();
        let connection = call.connection;
        let thread = std::thread::Builder::new()
            .name("caller-thread-authority".into())
            .spawn(move || {
                let connection = seeddesk_core::socket_end::EndOnDrop::new(connection);
                let run = || -> Result<()> {
                    let caller_facts =
                        thread_facts::capture_caller(Path::new("/proc"), uid, authority.caller())?;
                    Lease {
                        connection,
                        uid,
                        authority,
                        caller_facts,
                        proofs: Proofs::default(),
                    }
                    .run()
                };
                // No client content is retained or logged; a failed lease closes
                // its socket and every proof becomes unusable with it.
                let _ = run();
            });
        if let Ok(thread) = thread {
            self.thread_authorities.active.push(Worker {
                end,
                thread,
                active_desktop,
            });
        } else {
            desktop_service::shutdown_call(&end);
        }
    }

    fn prepare_thread_authority(
        &mut self,
        call: &IncomingServiceCall,
        identity: &ApplicationConnectionIdentity,
        origin: &DesktopServiceOrigin,
    ) -> Result<service_principals::ServiceCallerProof> {
        ensure!(
            call.body.is_empty() && call.descriptor.is_none(),
            "authority handshake has no feature payload"
        );
        self.desktop_service_caller_proof(call, identity, origin)
            .context("unauthenticated service caller")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_targets_deduplicate_and_retired_incarnations_never_reuse_proof_ids() {
        let mut proofs = Proofs::default();
        let target = (41, 42, 73); // process, thread, incarnation
        let first = proofs.insert(target, PartialEq::eq).unwrap();
        for _ in 0..wire::MAX_PROOFS * 4 {
            assert_eq!(proofs.insert(target, PartialEq::eq), Some(first));
        }
        for thread in 1..wire::MAX_PROOFS {
            assert!(proofs
                .insert((41, thread as u32, 73), PartialEq::eq)
                .is_some());
        }
        assert!(proofs.insert((99, 100, 1), PartialEq::eq).is_none());
        proofs.retain(|(_, _, birth)| *birth != 73);
        assert!(!proofs.records.contains_key(&first));
        let replacement = proofs.insert((41, 42, 74), PartialEq::eq).unwrap();
        assert!(replacement > first);
        assert_eq!(proofs.records.get(&replacement), Some(&(41, 42, 74)));
    }

    #[test]
    fn terminal_authority_cleanup_joins_cancelled_workers_even_with_socket_copies() {
        use std::{
            io::Read,
            sync::{
                atomic::{AtomicBool, Ordering},
                Arc,
            },
        };
        let (end, mut peer) = UnixStream::pair().unwrap();
        let inherited_copy = end.try_clone().unwrap();
        let joined = Arc::new(AtomicBool::new(false));
        let finished = joined.clone();
        let thread = std::thread::spawn(move || {
            let mut byte = [0];
            assert_eq!(peer.read(&mut byte).unwrap(), 0);
            finished.store(true, Ordering::Release);
        });
        let mut authorities = ThreadAuthorities {
            active: vec![Worker {
                end: end.into(),
                thread,
                active_desktop: true,
            }],
            retiring: Vec::new(),
        };
        authorities.close_active_desktop();
        assert!(authorities.active.is_empty());
        drop(authorities);
        assert!(joined.load(Ordering::Acquire));
        drop(inherited_copy);
    }
}
