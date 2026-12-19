//! Broker custody for one lazy, independently launched cooperation helper.
//! No bus method, channel meaning, or application identity is policy here.

use super::*;
use seeddesk_core::{
    cooperation_host::{self as wire, HostBusIdentity, HostControl, HostReply, Reply, Request},
    process_facts::ProcessReference,
    socket_end::{end_socket, EndOnDrop},
};
use std::{
    os::{
        fd::AsFd,
        unix::{ffi::OsStringExt, net::UnixStream},
    },
    sync::{Mutex, PoisonError},
};

const HOST_ACK_TIMEOUT: Duration = Duration::from_secs(30);

/// This state is deliberately independent of the replaceable generation and
/// every client application's cgroup. Dropping it ends control for all copies.
pub(super) struct CooperationHost {
    serial: u64,
    source: Option<RegistrationToken>,
    registry_directory: Option<PathBuf>,
    launcher: ActiveApplication,
    _image: Arc<File>,
    worker: RetainedWorker<bool>,
    admission: Arc<AdmissionQueue<LeaseRequest>>,
    next_lease: u64,
}

/// Owns the entire launch/supervision/cleanup chain. A worker cannot create a
/// process until its owner and completion source are installed in Runtime.
struct RetainedWorker<T> {
    thread: Option<seeddesk_wait::Thread<T>>,
    start: Option<std::sync::mpsc::SyncSender<()>>,
    stop: EndOnDrop<UnixStream>,
    cancel: Arc<seeddesk_wait::Flag>,
}

impl<T> RetainedWorker<T> {
    fn activate(&mut self) -> Result<()> {
        if let Some(start) = self.start.take() {
            start
                .send(())
                .context("cooperation supervisor exited before start")?;
        }
        Ok(())
    }

    fn cancel(&mut self) {
        self.start.take();
        self.cancel.raise();
        end_socket(&*self.stop);
    }

    fn join_finished(&mut self) -> Option<std::thread::Result<T>> {
        if !self
            .thread
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            return None;
        }
        self.thread.take().map(|worker| worker.join())
    }
}

impl<T> Drop for RetainedWorker<T> {
    fn drop(&mut self) {
        // Live owners are dropped only in terminal Runtime teardown, after
        // dispatch ends. Completion callbacks take an already-finished handle.
        self.cancel();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdmissionPhase {
    Accepting,
    Retiring,
    Stopped,
}

struct AdmissionState<T> {
    phase: AdmissionPhase,
    queued: VecDeque<T>,
}

/// Enqueue and the empty-to-retiring transition share this one short lock.
/// Once fenced, new calls remain in custody for the successor rather than
/// reaching a helper that the broker has already told to stop.
struct AdmissionQueue<T> {
    state: Mutex<AdmissionState<T>>,
    wake: seeddesk_wait::Wake,
    capacity: usize,
}

impl<T> AdmissionQueue<T> {
    fn new(capacity: usize) -> io::Result<Self> {
        Ok(Self {
            state: Mutex::new(AdmissionState {
                phase: AdmissionPhase::Accepting,
                queued: VecDeque::new(),
            }),
            wake: seeddesk_wait::Wake::new()?,
            capacity,
        })
    }

    fn try_enqueue(&self, request: T) -> std::result::Result<(), T> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.phase == AdmissionPhase::Stopped || state.queued.len() >= self.capacity {
            return Err(request);
        }
        state.queued.push_back(request);
        drop(state);
        let _ = self.wake.wake();
        Ok(())
    }

    fn receive(&self) -> Option<T> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.phase != AdmissionPhase::Accepting {
            return None;
        }
        let request = state.queued.pop_front();
        if state.queued.is_empty() {
            // Clear wake under lock so a concurrent enqueue cannot lose its wakeup.
            let _ = self.wake.clear();
        }
        request
    }

    fn retire_if_idle(&self, resources_idle: bool) -> bool {
        if !resources_idle {
            return false;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.phase != AdmissionPhase::Accepting || !state.queued.is_empty() {
            return false;
        }
        state.phase = AdmissionPhase::Retiring;
        true
    }

    /// Close admission and return held calls. Only confirmed tree retirement
    /// followed by a namespace release request may authorize a successor.
    fn close_and_take(&self) -> VecDeque<T> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.phase = AdmissionPhase::Stopped;
        std::mem::take(&mut state.queued)
    }
}

impl CooperationHost {
    pub(super) fn registry_directories(&self) -> Vec<PathBuf> {
        self.registry_directory.iter().cloned().collect()
    }
}

struct LeaseRequest {
    control: HostControl,
    connection: EndOnDrop<OwnedFd>,
    client: EndOnDrop<UnixStream>,
    host: EndOnDrop<UnixStream>,
    bus: Option<OwnedFd>,
    proof: service_principals::RegisteredBusIdentity,
}

struct LiveLease {
    // Retain a duplicate of the helper's end only. This never keeps the
    // client's end alive and revokes every inherited copy when proof ends.
    endpoint: EndOnDrop<UnixStream>,
    proof: service_principals::RegisteredBusIdentity,
}

impl Runtime {
    /// Consume only the generic body after the existing header authentication.
    /// A body selecting this service never falls through to generation policy.
    pub(super) fn intercept_cooperation_host_call(
        &mut self,
        mut call: IncomingServiceCall,
    ) -> Option<IncomingServiceCall> {
        let value = serde_json::from_slice::<serde_json::Value>(&call.body).ok();
        if value
            .as_ref()
            .and_then(|value| value.get("service"))
            .and_then(|value| value.as_str())
            != Some(wire::SERVICE)
        {
            return Some(call);
        }
        if self
            .cooperation_host
            .as_ref()
            .is_some_and(|host| host.source.is_none())
        {
            self.finish_cooperation_host();
        }
        let result = (|| -> Result<()> {
            let request: Request = serde_json::from_slice(&call.body)?;
            request.validate()?;
            ensure!(
                call.delegated_pid.is_none() && call.delegated_process.is_none(),
                "cooperation registration cannot delegate a process"
            );
            let Request::RegisterLaunch {
                registry,
                registry_path,
                separate,
                ..
            } = request;
            ensure!(
                !call.active_desktop,
                "the desktop is not an application bus holder"
            );
            let identity = self
                .application_identity_for_process(call.peer_pid)
                .context("cooperation caller has no registered launch")?;
            let descriptor = call
                .descriptor
                .as_ref()
                .context("cooperation launch omitted its connected bus")?;
            let connected = UnixStream::from(descriptor.try_clone()?);
            let registered = self
                .registered_cooperation_bus(call.peer_pid, identity.instance, &connected)
                .context("cooperation bus has no accepted original service domain")?;
            let binding = registered.binding();
            let bus = HostBusIdentity {
                socket_path: PathBuf::from(OsString::from_vec(binding.socket.clone())),
                socket_device: binding.socket_device,
                socket_inode: binding.socket_inode,
                guid: binding.guid.clone(),
                peer_pid: binding.daemon.pid,
                peer_start_ticks: binding.daemon.start_ticks,
            };
            let launcher = self
                .cooperation_host
                .is_none()
                .then(|| self.retained_cooperation_launcher(registered.owner()))
                .transpose()?;
            let control = HostControl::RegisterLaunch {
                lease: 1,
                bus,
                registry,
                registry_path,
                separate,
                application: identity.application_id,
            };
            self.enqueue_cooperation_lease(&mut call, control, registered, launcher)
        })();
        if let Err(error) = result {
            warn!(event = "cooperation_host_request_refused", error = %format_args!("{error:#}"));
            desktop_service::shutdown_call(&call.connection);
        }
        None
    }

    fn retained_cooperation_launcher(
        &self,
        owner: DesktopApplicationInstance,
    ) -> Result<(ActiveApplication, Arc<File>)> {
        let child = self
            .application_children
            .iter()
            .find(|child| child.instance == owner)
            .context("cooperation launch retired")?;
        ensure!(
            child.relay_launcher,
            "cooperation launch has no accepted launcher role"
        );
        let application = child
            .cooperation_host_launcher
            .as_ref()
            .context("cooperation launch retained no accepted primary launcher")?
            .application();
        retained_launcher(application, child.launcher_image.clone())
    }

    fn enqueue_cooperation_lease(
        &mut self,
        call: &mut IncomingServiceCall,
        mut control: HostControl,
        proof: service_principals::RegisteredBusIdentity,
        launcher: Option<(ActiveApplication, Arc<File>)>,
    ) -> Result<()> {
        // Prepare the caller's descriptors before creating a gated worker, so
        // a local allocation failure cannot leave an unused startup parked.
        let (client, endpoint) = UnixStream::pair()?;
        let connection = EndOnDrop::new(call.connection.try_clone()?);
        if self.cooperation_host.is_none() {
            let (application, image) =
                launcher.context("cooperation helper needs an accepted launcher")?;
            self.start_cooperation_host(application, image)?;
        }
        let host = self
            .cooperation_host
            .as_mut()
            .context("cooperation helper did not start")?;
        let lease = host.next_lease;
        host.next_lease = lease
            .checked_add(1)
            .context("cooperation lease identities exhausted")?;
        match &mut control {
            HostControl::RegisterLaunch { lease: slot, .. } => *slot = lease,
            HostControl::Stop {} => bail!("a client cannot stop cooperation control"),
        }
        let request = LeaseRequest {
            control,
            connection,
            client: EndOnDrop::new(client),
            host: EndOnDrop::new(endpoint),
            bus: call.descriptor.take(),
            proof,
        };
        host.admission
            .try_enqueue(request)
            .map_err(|_| anyhow!("cooperation helper admission queue is full or closed"))?;
        host.worker.activate()?;
        Ok(())
    }

    fn start_cooperation_host(
        &mut self,
        application: ActiveApplication,
        image: Arc<File>,
    ) -> Result<()> {
        let serial = self.next_application_runtime;
        self.next_application_runtime = serial
            .checked_add(1)
            .context("application runtime identities exhausted")?;
        let context = self.remote_launch_context(serial)?;
        ensure!(
            context.has_dedicated_group_or_plan(),
            "cooperation helper requires an exclusive per-launch control group for tree custody"
        );
        let slot = BrokerLaunchSlot::claim()?;
        let (control, inherited) = UnixStream::pair()?;
        let stop = EndOnDrop::new(control.try_clone()?);
        let control = EndOnDrop::new(control);
        let admission = Arc::new(AdmissionQueue::new(MAX_DESKTOP_SERVICE_REQUESTS)?);
        let requests = admission.clone();
        let cancel = Arc::new(seeddesk_wait::Flag::new()?);
        let cancellation = cancel.clone();
        let (start, start_gate) = std::sync::mpsc::sync_channel::<()>(1);
        let (started, launch_source) = self.register_launch_completion(
            application.registry_directories(),
            |runtime, result: std::result::Result<(Option<u64>, ProcessReference), String>| {
                match result {
                    Ok((Some(serial), process)) => runtime.application_network.process_started(
                        serial,
                        process.pid,
                        process.start_ticks,
                    ),
                    Ok((None, _)) => {}
                    Err(error) => warn!(event = "cooperation_host_start_failed", %error),
                }
            },
        )?;
        let launcher = application.clone();
        let retained_image = image.clone();
        let capacity = self.desktop_service_limits.subscriptions;
        let worker = seeddesk_wait::spawn(
            thread::Builder::new().name("seeddesk-cooperation".into()),
            move || {
                // On thread/source creation failure the sender is dropped:
                // no process, namespace or unowned cleanup was started.
                if start_gate.recv().is_err() || cancellation.is_raised() {
                    return true;
                }
                let result = crate::spawner::with_cancellation(cancellation, || {
                    context.helper_checked(
                        application,
                        BTreeMap::new(),
                        ApplicationStart {
                            admission: None,
                            retained_control: Some(Arc::new(inherited.into())),
                            program_image: Some(retained_image.clone()),
                            required_executable: None,
                            half: ApplicationHalf::Window,
                            standard_input: crate::spawner::Stream::Null,
                            standard_output: None,
                            activation_token: None,
                        },
                    )
                });
                let helper = match result {
                    Ok(helper) => helper,
                    Err(HelperStartError::BeforeBirth(error)) => {
                        let _ = started.send((slot, Err(format!("{error:#}"))));
                        // Close and drain requests on pre-birth refusal so finish_cooperation_host
                        // does not retry in a loop.
                        requests.close_and_take();
                        return true;
                    }
                    Err(HelperStartError::MaybeBorn(error)) => {
                        let _ = started.send((slot, Err(format!("{error:#}"))));
                        // Reply allocation/output or cancellation can fail
                        // after birth. No generic error is a no-birth receipt.
                        return false;
                    }
                };
                let (directory, network, workspace, application) = helper.into_supervised_parts();
                // Construct the worker-local cleanup guard before any
                // fallible identity work. Its Drop waits here, never on-loop.
                let mut owned = HostProcess {
                    resources: Some((directory, application, workspace)),
                    _image: retained_image,
                    process: None,
                };
                let identity = (|| -> Result<ProcessReference> {
                    let pid = owned.child().id();
                    owned.process = Some(crate::spawner::ManagedChild::pidfd(owned.child())?);
                    let process = owned.process.as_ref().unwrap();
                    ensure!(
                        host_process_alive(process),
                        "cooperation helper exited before identity"
                    );
                    let observer = ProcessReference {
                        pid,
                        start_ticks: process_start_ticks(pid)?,
                    };
                    ensure!(
                        host_process_alive(process),
                        "cooperation helper exited during identity"
                    );
                    Ok(observer)
                })();
                let result = match identity {
                    Ok(observer) => {
                        if started.send((slot, Ok((network, observer)))).is_ok() {
                            supervise_host(
                                &control,
                                &requests,
                                owned.process.as_ref().unwrap(),
                                observer,
                                capacity,
                            )
                        } else {
                            Ok(())
                        }
                    }
                    Err(error) => {
                        let _ = started.send((slot, Err(format!("{error:#}"))));
                        Err(error)
                    }
                };
                end_socket(&*control);
                let cleaned = owned.stop();
                if let Err(error) = result {
                    warn!(event = "cooperation_host_stopped", error = %format_args!("{error:#}"));
                }
                cleaned
            },
        );
        let worker = match worker {
            Ok(worker) => worker,
            Err(error) => {
                self.loop_handle.remove(launch_source);
                self.pending_launch_completions
                    .retain(|pending| *pending != launch_source);
                self.pending_launch_registry_directories
                    .retain(|(pending, _)| *pending != launch_source);
                self.resume_startup_service_calls(false);
                return Err(error).context("start cooperation supervisor");
            }
        };
        self.cooperation_host = Some(CooperationHost {
            serial,
            source: None,
            registry_directory: launcher.registry_directory.clone(),
            launcher,
            _image: image,
            worker: RetainedWorker {
                thread: Some(worker),
                start: Some(start),
                stop,
                cancel,
            },
            admission,
            next_lease: 1,
        });
        let install = (|| -> Result<RegistrationToken> {
            let finished = self
                .cooperation_host
                .as_ref()
                .unwrap()
                .worker
                .thread
                .as_ref()
                .unwrap()
                .as_fd()
                .try_clone_to_owned()?;
            self.loop_handle
                .insert_source(
                    Generic::new(finished, Interest::READ, Mode::Level),
                    move |_, _, runtime| {
                        if runtime
                            .cooperation_host
                            .as_ref()
                            .is_some_and(|host| host.serial == serial)
                        {
                            runtime.finish_cooperation_host();
                        }
                        Ok(PostAction::Remove)
                    },
                )
                .map_err(|error| anyhow!("insert cooperation supervisor completion: {error}"))
        })();
        match install {
            Ok(source) => {
                self.cooperation_host.as_mut().unwrap().source = Some(source);
                // The first request (or all staged requests) must be queued
                // before activate, so startup cannot retire an empty mailbox.
                Ok(())
            }
            Err(error) => {
                // Retain the handle until a subsequent loop event or terminal
                // teardown can join it. Closing the gate forbids any spawn.
                let host = self.cooperation_host.as_mut().unwrap();
                host.admission.close_and_take();
                host.worker.cancel();
                Err(error)
            }
        }
    }

    fn finish_cooperation_host(&mut self) {
        let Some(host) = self.cooperation_host.as_mut() else {
            return;
        };
        let Some(result) = host.worker.join_finished() else {
            return;
        };
        if let Some(source) = host.source.take() {
            self.loop_handle.remove(source);
        }
        if !matches!(result, Ok(true)) {
            // A panic or unconfirmed tree retirement cannot authorize a
            // successor. Keep the exact image/directory in broker custody.
            host.admission.close_and_take();
            host.worker.cancel();
            warn!(event = "cooperation_host_cleanup_unconfirmed");
            return;
        }
        let host = self.cooperation_host.take().unwrap();
        let staged = live_staged_requests(host.admission.close_and_take());
        if staged.is_empty() || !self.running.load(Ordering::Acquire) {
            return;
        }
        if let Err(error) = self.start_cooperation_host(host.launcher.clone(), host._image.clone())
        {
            warn!(event = "cooperation_host_restart_failed", error = %format_args!("{error:#}"));
            return;
        }
        let successor = self
            .cooperation_host
            .as_mut()
            .expect("successful helper start retains custody");
        successor.next_lease = host.next_lease;
        for request in staged {
            if successor.admission.try_enqueue(request).is_err() {
                warn!(event = "cooperation_host_staged_admission_failed");
            }
        }
        if let Err(error) = successor.worker.activate() {
            warn!(event = "cooperation_host_restart_failed", %error);
        }
    }

    pub(super) fn stop_cooperation_host(&mut self) {
        if let Some(mut host) = self.cooperation_host.take() {
            // Called after the event loop: revoke every inherited control,
            // cancel startup, then join the one retained worker. It owns both
            // launch and cleanup, so no completion callback is needed to stop.
            host.worker.cancel();
            if let Some(source) = host.source.take() {
                self.loop_handle.remove(source);
            }
            drop(host);
        }
    }
}

fn retained_launcher(
    mut application: ActiveApplication,
    image: Arc<File>,
) -> Result<(ActiveApplication, Arc<File>)> {
    ensure!(
        application.spec.launcher.is_none() && application.launcher_executable.is_none(),
        "cooperation primary launcher is itself wrapped"
    );
    let expected = image.metadata()?;
    let accepted = fs::metadata(&application.executable)?;
    ensure!(
        expected.is_file()
            && accepted.is_file()
            && (expected.dev(), expected.ino()) == (accepted.dev(), accepted.ino()),
        "cooperation primary differs from the retained launcher image"
    );
    // The start executes this retained image (`ApplicationStart::
    // program_image`), never the path: a replacement pathname cannot
    // retarget it.
    application.spec.arguments = vec![ApplicationValue::Literal {
        text: wire::HOST_ARGUMENT.into(),
    }];
    application.spec.background = None;
    application.spec.environment.clear();
    Ok((application, image))
}

/// Created and dropped only on the retained supervisor. Cleanup remains on
/// that worker during errors and unwinding; no fallback thread is detached.
struct HostProcess {
    resources: Option<(PathBuf, StartedApplication, LaunchWorkspace)>,
    _image: Arc<File>,
    process: Option<OwnedFd>,
}

impl HostProcess {
    fn child(&self) -> &crate::spawner::LaunchChild {
        &self
            .resources
            .as_ref()
            .expect("host resources retained")
            .1
            .child
    }

    fn stop(mut self) -> bool {
        self.resources
            .take()
            .is_none_or(|(directory, started, workspace)| {
                cleanup_host_resources(directory, started, workspace, self.process.take())
            })
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        if let Some((directory, started, workspace)) = self.resources.take() {
            let _ = cleanup_host_resources(directory, started, workspace, self.process.take());
        }
    }
}

fn cleanup_host_resources(
    directory: PathBuf,
    mut started: StartedApplication,
    workspace: LaunchWorkspace,
    process: Option<OwnedFd>,
) -> bool {
    if !stop_host_tree(&mut started.child, process.as_ref(), |child| {
        child.stop_tree()
    }) {
        warn!(event = "cooperation_host_stop_unconfirmed");
        return false;
    }
    // Queue fixed namespace retirement only after positive leader and descendant retirement proof:
    // the fixed spawner retains the namespace across async filesystem cleanup, so this receipt
    // means tree empty and release requested.
    drop(started);
    remove_application_runtime_directory(&directory);
    drop(workspace);
    true
}

fn stop_host_tree<C: crate::spawner::ManagedChild>(
    child: &mut C,
    process: Option<&OwnedFd>,
    retire_tree: impl FnOnce(&mut C) -> io::Result<()>,
) -> bool {
    let tree_retired = retire_tree(child);
    // Also stop the exact leader when the root exchange fails. This is not
    // descendant proof and can never open the namespace/successor gate alone.
    let _ = child.kill();
    let waited = child.wait().is_ok();
    let leader_stopped = process.map_or(waited, |process| {
        seeddesk_wait::ready(
            process,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
        )
        .unwrap_or(false)
    });
    tree_retired.is_ok() && leader_stopped
}

fn host_process_alive(process: &OwnedFd) -> bool {
    seeddesk_wait::ready(
        process,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now,
    )
    .is_ok_and(|ended| !ended)
}

fn supervise_host(
    control: &UnixStream,
    requests: &AdmissionQueue<LeaseRequest>,
    process: &OwnedFd,
    observer: ProcessReference,
    capacity: usize,
) -> Result<()> {
    control.set_read_timeout(Some(HOST_ACK_TIMEOUT))?;
    control.set_write_timeout(Some(HOST_ACK_TIMEOUT))?;
    let mut leases = Vec::<LiveLease>::new();
    let mut pending = BTreeMap::<u64, LeaseRequest>::new();
    loop {
        prune_leases(&mut leases);
        pending.retain(|_, request| {
            request.proof.revalidate() && !desktop_service::connection_closed(&request.connection)
        });
        while let Some(mut request) = requests.receive() {
            if leases.len().saturating_add(pending.len()) >= capacity
                || !request.proof.revalidate()
                || desktop_service::connection_closed(&request.connection)
            {
                continue;
            }
            let lease = request
                .control
                .lease()
                .context("lease request has no identity")?;
            let mut descriptors = Vec::new();
            if let Some(bus) = &request.bus {
                descriptors.push(bus.as_fd());
            }
            descriptors.push(request.host.as_fd());
            wire::send_control(control, &request.control, &descriptors)?;
            drop(descriptors);
            request.bus = None;
            ensure!(
                !pending.contains_key(&lease),
                "repeated cooperation lease identity"
            );
            pending.insert(lease, request);
        }
        if requests.retire_if_idle(leases.is_empty() && pending.is_empty()) {
            wire::send_control(control, &HostControl::Stop {}, &[])?;
            return Ok(());
        }
        // No timer or filesystem rescan: authority/process/lease/control
        // descriptors and queued requests are the complete wake-up set.
        let mut waits = vec![
            (control.as_fd(), seeddesk_wait::Interest::Readable),
            (process.as_fd(), seeddesk_wait::Interest::Readable),
            (requests.wake.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        for request in pending.values() {
            waits.push((request.connection.as_fd(), seeddesk_wait::Interest::Ended));
            waits.extend(
                request
                    .proof
                    .handles()
                    .into_iter()
                    .map(|fd| (fd, seeddesk_wait::Interest::Readable)),
            );
        }
        for lease in &leases {
            waits.push((lease.endpoint.as_fd(), seeddesk_wait::Interest::Ended));
            waits.extend(
                lease
                    .proof
                    .handles()
                    .into_iter()
                    .map(|fd| (fd, seeddesk_wait::Interest::Readable)),
            );
        }
        let ready = seeddesk_wait::first_readiness(&waits, &seeddesk_wait::Forever)?;
        drop(waits);
        match ready {
            Some((0, readiness)) if readiness.ended() => return Ok(()),
            Some((0, _)) => {
                let reply = wire::receive_reply(control)?;
                // A cancelled pending call can have a late acknowledgement;
                // its already-ended lease must never be resurrected.
                let Some(request) = pending.remove(&reply.lease()) else {
                    continue;
                };
                if matches!(reply, HostReply::Ready { .. })
                    && host_process_alive(process)
                    && request.proof.revalidate()
                    && !desktop_service::connection_closed(&request.connection)
                {
                    let body = serde_json::to_vec(&Reply::Ready { observer })?;
                    let descriptor = request.client.as_fd().try_clone_to_owned()?;
                    if desktop_service::answer_call_with_descriptor(
                        &request.connection,
                        &body,
                        &descriptor,
                    )
                    .is_ok()
                    {
                        drop(request.client.into_inner());
                        leases.push(LiveLease {
                            endpoint: request.host,
                            proof: request.proof,
                        });
                    }
                }
            }
            Some((1, _)) => return Ok(()),
            _ => {}
        }
    }
}

fn prune_leases(leases: &mut Vec<LiveLease>) {
    leases.retain(|lease| {
        lease.proof.revalidate()
            && !seeddesk_wait::ready(
                &*lease.endpoint,
                seeddesk_wait::Interest::Ended,
                &seeddesk_wait::Now,
            )
            .unwrap_or(true)
    });
}

fn live_staged_requests(mut requests: VecDeque<LeaseRequest>) -> VecDeque<LeaseRequest> {
    requests.retain(|request| {
        request.proof.revalidate() && !desktop_service::connection_closed(&request.connection)
    });
    requests
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn cleanup_uses_the_owned_child_even_after_its_numeric_pid_was_reused() {
        struct ChildLease {
            token: u64,
            already_reaped: bool,
            wait_fails: bool,
            calls: Vec<(&'static str, u64)>,
        }
        impl crate::spawner::ManagedChild for ChildLease {
            fn id(&self) -> u32 {
                panic!("cached numeric PID must never select a cleanup target")
            }
            fn kill(&mut self) -> io::Result<()> {
                self.calls.push(("kill_exact_lease", self.token));
                if self.already_reaped {
                    Err(io::Error::from_raw_os_error(libc::ESRCH))
                } else {
                    Ok(())
                }
            }
            fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
                panic!("cleanup must wait on its retained child")
            }
            fn wait(&mut self) -> io::Result<ExitStatus> {
                self.calls.push(("wait_exact_lease", self.token));
                if self.wait_fails {
                    Err(io::Error::other("owned status unavailable"))
                } else {
                    Ok(ExitStatus::from_raw(0))
                }
            }
            fn pidfd(&self) -> io::Result<OwnedFd> {
                panic!("cleanup must not repin a cached numeric PID")
            }
        }
        for already_reaped in [false, true] {
            for wait_fails in [false, true] {
                for tree_fails in [false, true] {
                    let mut child = ChildLease {
                        token: 71,
                        already_reaped,
                        wait_fails,
                        calls: Vec::new(),
                    };
                    let retired = stop_host_tree(&mut child, None, |child| {
                        child.calls.push(("retire_exact_tree", child.token));
                        if tree_fails {
                            Err(io::Error::other("no positive tree receipt"))
                        } else {
                            Ok(())
                        }
                    });
                    assert_eq!(retired, !wait_fails && !tree_fails);
                    assert_eq!(
                        child.calls,
                        [
                            ("retire_exact_tree", 71),
                            ("kill_exact_lease", 71),
                            ("wait_exact_lease", 71)
                        ]
                    );
                }
            }
        }
    }

    #[test]
    fn unactivated_worker_is_cancelled_and_joined_without_starting_a_helper() {
        let (control, _helper) = UnixStream::pair().unwrap();
        let (start, gate) = std::sync::mpsc::sync_channel::<()>(1);
        let entered = Arc::new(AtomicBool::new(false));
        let completed = Arc::new(AtomicBool::new(false));
        let did_enter = entered.clone();
        let did_complete = completed.clone();
        let thread = seeddesk_wait::spawn(thread::Builder::new(), move || {
            if gate.recv().is_ok() {
                did_enter.store(true, Ordering::Release);
            }
            did_complete.store(true, Ordering::Release);
        })
        .unwrap();
        let mut worker = RetainedWorker {
            thread: Some(thread),
            start: Some(start),
            stop: EndOnDrop::new(control),
            cancel: Arc::new(seeddesk_wait::Flag::new().unwrap()),
        };
        assert!(
            worker.join_finished().is_none(),
            "closed start gate retains the live handle"
        );
        // Source installation failed: dropping this owner closes the start
        // gate and joins, so no launch or detached reaper can exist afterwards.
        drop(worker);
        assert!(!entered.load(Ordering::Acquire));
        assert!(completed.load(Ordering::Acquire));
    }

    #[test]
    fn terminal_worker_teardown_revokes_socket_copies_and_joins_cleanup() {
        let (control, mut helper) = UnixStream::pair().unwrap();
        let mut inherited_copy = helper.try_clone().unwrap();
        let (start, gate) = std::sync::mpsc::sync_channel::<()>(1);
        let (started, startup) = std::sync::mpsc::sync_channel::<()>(1);
        let cleaned = Arc::new(AtomicBool::new(false));
        let did_clean = cleaned.clone();
        let thread = seeddesk_wait::spawn(thread::Builder::new(), move || {
            gate.recv().unwrap();
            started.send(()).unwrap();
            assert_eq!(helper.read(&mut [0]).unwrap(), 0);
            did_clean.store(true, Ordering::Release);
        })
        .unwrap();
        let mut worker = RetainedWorker {
            thread: Some(thread),
            start: Some(start),
            stop: EndOnDrop::new(control),
            cancel: Arc::new(seeddesk_wait::Flag::new().unwrap()),
        };
        worker.activate().unwrap();
        startup.recv().unwrap();
        // The live worker is waiting for control EOF. Terminal drop first
        // cancels all copies, then waits for cleanup rather than detaching it.
        assert!(worker.join_finished().is_none());
        let cancelled = worker.cancel.clone();
        drop(worker);
        assert!(cancelled.is_raised());
        assert!(cleaned.load(Ordering::Acquire));
        assert_eq!(inherited_copy.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn completion_event_joins_the_finished_worker_once() {
        let (control, _helper) = UnixStream::pair().unwrap();
        let thread = seeddesk_wait::spawn(thread::Builder::new(), || 71).unwrap();
        // Await an explicit completion descriptor, without a wall-clock or
        // scheduling assumption, just as the loop's readable source does.
        assert!(thread.wait(&seeddesk_wait::Forever).unwrap());
        let mut worker = RetainedWorker {
            thread: Some(thread),
            start: None,
            stop: EndOnDrop::new(control),
            cancel: Arc::new(seeddesk_wait::Flag::new().unwrap()),
        };
        assert_eq!(worker.join_finished().unwrap().unwrap(), 71);
        assert!(worker.thread.is_none());
        assert!(worker.join_finished().is_none());
    }

    #[test]
    fn admission_before_the_retirement_fence_keeps_the_helper_accepting() {
        let queue = AdmissionQueue::new(2).unwrap();
        queue.try_enqueue(1).unwrap();
        assert_eq!(queue.receive(), Some(1));
        // The first request was refused and the supervisor observed no live
        // resources. A new call wins the lock before its retirement check.
        queue.try_enqueue(2).unwrap();
        assert!(!queue.retire_if_idle(true));
        assert_eq!(queue.receive(), Some(2));
        assert!(
            !queue.retire_if_idle(false),
            "a pending ACK or live lease prevents retirement"
        );
        assert!(queue.retire_if_idle(true));
    }

    #[test]
    fn admission_after_the_fence_waits_for_cleanup_and_reaches_one_successor() {
        let old = AdmissionQueue::new(2).unwrap();
        assert!(old.retire_if_idle(true));
        // Both calls arrive while the old helper is stopping. Its receiver
        // must not consume either, even though the ordinary wake is readable.
        old.try_enqueue(7).unwrap();
        old.try_enqueue(8).unwrap();
        assert!(seeddesk_wait::ready(
            &old.wake,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap());
        assert_eq!(old.receive(), None);
        assert_eq!(
            old.try_enqueue(9),
            Err(9),
            "staging keeps the same capacity"
        );
        let staged = old.close_and_take();
        assert_eq!(old.try_enqueue(10), Err(10));
        assert_eq!(old.receive(), None);
        let successor = AdmissionQueue::new(2).unwrap();
        for request in staged {
            successor.try_enqueue(request).unwrap();
        }
        assert_eq!(successor.receive(), Some(7));
        assert_eq!(successor.receive(), Some(8));
        assert_eq!(successor.receive(), None);
    }

    fn test_register_launch(
        lease: u64,
        proof: &service_principals::RegisteredBusIdentity,
    ) -> HostControl {
        let binding = proof.binding();
        HostControl::RegisterLaunch {
            lease,
            bus: HostBusIdentity {
                socket_path: PathBuf::from(OsString::from_vec(binding.socket.clone())),
                socket_device: binding.socket_device,
                socket_inode: binding.socket_inode,
                guid: binding.guid.clone(),
                peer_pid: binding.daemon.pid,
                peer_start_ticks: binding.daemon.start_ticks,
            },
            registry: seeddesk_core::application_cooperation::CooperationRegistry::default(),
            registry_path: PathBuf::from("/run/user/1000/fixture-registry.json"),
            separate: false,
            application: String::new(),
        }
    }

    #[test]
    fn staged_call_keeps_exact_proof_and_descriptors_but_cancellation_releases_them() {
        let (connection, caller) = UnixStream::pair().unwrap();
        let (client, endpoint) = UnixStream::pair().unwrap();
        let mut witness = endpoint.try_clone().unwrap();
        witness.set_nonblocking(true).unwrap();
        let live = service_principals::LiveFixture::new();
        let proof = live.proof.clone();
        let proof_descriptor = proof.handles()[0].as_raw_fd();
        let connection_descriptor = connection.as_raw_fd();
        let client_descriptor = client.as_raw_fd();
        let control = test_register_launch(29, &proof);
        let request = LeaseRequest {
            control,
            connection: EndOnDrop::new(connection.into()),
            client: EndOnDrop::new(client),
            host: EndOnDrop::new(endpoint),
            bus: None,
            proof,
        };
        let queue = AdmissionQueue::new(1).unwrap();
        assert!(queue.retire_if_idle(true));
        assert!(queue.try_enqueue(request).is_ok());
        assert!(queue.receive().is_none());
        let staged = live_staged_requests(queue.close_and_take());
        assert_eq!(staged.len(), 1);
        let retained = staged.front().unwrap();
        assert_eq!(retained.control.lease(), Some(29));
        assert_eq!(retained.connection.as_raw_fd(), connection_descriptor);
        assert_eq!(retained.client.as_raw_fd(), client_descriptor);
        assert_eq!(retained.proof.handles()[0].as_raw_fd(), proof_descriptor);
        drop(EndOnDrop::new(caller));
        assert!(live_staged_requests(staged).is_empty());
        assert_eq!(witness.read(&mut [0]).unwrap(), 0);
    }

    fn primary(path: &Path, directory: &Path) -> ActiveApplication {
        ActiveApplication {
            spec: ApplicationSpec {
                launcher: None,
                id: "fixture-primary".into(),
                source: ApplicationSource::Bundled {
                    artifact: "fixture-primary".into(),
                },
                arguments: vec![ApplicationValue::Literal {
                    text: "caller-argument".into(),
                }],
                working_directory: ApplicationWorkingDirectory::SessionHome,
                environment: BTreeMap::from([(
                    seeddesk_core::application_cooperation::REGISTRY_ENVIRONMENT.into(),
                    ApplicationValue::Literal {
                        text: "/fixture/immutable.json".into(),
                    },
                )]),
                display_server: ApplicationDisplayServer::Wayland,
                background: Some(Vec::new()),
            },
            executable: path.to_owned(),
            launcher_executable: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            registry_directory: Some(directory.to_owned()),
            build_id: None,
            app_sandbox: None,
        }
    }

    #[test]
    fn retained_helper_runs_only_the_exact_primary_with_fixed_arguments() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("primary");
        seeddesk_atomic_file::write(&path, b"accepted image").unwrap();
        let image = Arc::new(File::open(&path).unwrap());
        let (selected, pinned) =
            retained_launcher(primary(&path, directory.path()), image).unwrap();
        assert_eq!(
            selected.spec.arguments,
            vec![ApplicationValue::Literal {
                text: wire::HOST_ARGUMENT.into()
            }]
        );
        assert!(selected.spec.environment.is_empty());
        assert!(selected.spec.background.is_none());
        assert_eq!(
            selected.registry_directories(),
            vec![directory.path().to_owned()]
        );
        // Path replacement cannot retarget the command after acceptance: the
        // start executes the retained image, never the path.
        fs::remove_file(&path).unwrap();
        seeddesk_atomic_file::write(&path, b"replacement image").unwrap();
        let start = ApplicationStart {
            admission: None,
            retained_control: None,
            program_image: Some(pinned.clone()),
            required_executable: None,
            half: ApplicationHalf::Window,
            standard_input: crate::spawner::Stream::Null,
            standard_output: None,
            activation_token: None,
        };
        let launch = launch_command(
            &std::process::Command::new(&selected.executable),
            &start,
            None,
        );
        let held = launch
            .program()
            .descriptor()
            .unwrap()
            .try_clone_to_owned()
            .unwrap();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut File::from(held), &mut bytes).unwrap();
        assert_eq!(bytes, b"accepted image");
        assert!(retained_launcher(primary(&path, directory.path()), pinned).is_err());
    }

    #[test]
    fn a_payload_or_wrapped_primary_cannot_select_the_helper() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("primary");
        let payload = directory.path().join("payload");
        seeddesk_atomic_file::write(&path, b"same bytes").unwrap();
        seeddesk_atomic_file::write(&payload, b"same bytes").unwrap();
        let image = Arc::new(File::open(&path).unwrap());
        assert!(retained_launcher(primary(&payload, directory.path()), image.clone()).is_err());
        let mut wrapped = primary(&path, directory.path());
        wrapped.launcher_executable = Some(path);
        assert!(retained_launcher(wrapped, image).is_err());
    }

    #[test]
    fn ended_client_retires_lease_despite_a_duplicate_descriptor() {
        let (client, host) = UnixStream::pair().unwrap();
        let duplicate = client.try_clone().unwrap();
        let live = service_principals::LiveFixture::new();
        let mut leases = vec![LiveLease {
            endpoint: EndOnDrop::new(host),
            proof: live.proof.clone(),
        }];
        prune_leases(&mut leases);
        assert_eq!(leases.len(), 1);
        drop(EndOnDrop::new(client));
        prune_leases(&mut leases);
        assert!(leases.is_empty());
        assert_eq!((&duplicate).read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn pre_birth_refusal_drains_queued_requests_and_releases_custody_without_retry_loop() {
        let (connection, mut caller) = UnixStream::pair().unwrap();
        let (client, endpoint) = UnixStream::pair().unwrap();
        let live = service_principals::LiveFixture::new();
        let proof = live.proof.clone();
        let control = test_register_launch(1, &proof);
        let request = LeaseRequest {
            control,
            connection: EndOnDrop::new(connection.into()),
            client: EndOnDrop::new(client),
            host: EndOnDrop::new(endpoint),
            bus: None,
            proof,
        };
        let queue = AdmissionQueue::new(2).unwrap();
        assert!(queue.try_enqueue(request).is_ok());

        // Mirrors the HelperStartError::BeforeBirth arm in start_cooperation_host:
        // drain and close the queue so queued callers observe EOF immediately
        // and finish_cooperation_host sees no staged requests to loop on.
        drop(queue.close_and_take());
        assert_eq!(caller.read(&mut [0]).unwrap(), 0);
        assert!(live_staged_requests(queue.close_and_take()).is_empty());
    }
}
