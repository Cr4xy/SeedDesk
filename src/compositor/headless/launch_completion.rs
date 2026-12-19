//! Program preparation commits and cancels on the real broker loop.
use super::*;
use std::io::{Read, Write};

#[test]
fn a_completed_launch_releases_its_slot_before_admitting_the_next_worker() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 800, 600)]);
    let mut slots = (0..16)
        .map(|_| BrokerLaunchSlot::claim().unwrap())
        .collect::<Vec<_>>();
    assert!(BrokerLaunchSlot::claim().is_err());
    let completed = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = completed.clone();
    let (sender, _) = session
        .hold_launch_completion(None, move |_, ()| {
            let _next = BrokerLaunchSlot::claim().expect("the completed worker released its slot");
            observed.set(true);
        })
        .unwrap();
    sender.send((slots.pop().unwrap(), ())).unwrap();
    session.settle();
    assert!(completed.get());
    assert_eq!(session.runtime.pending_launch_completions.len(), 0);
    // The remaining admissions are still held, and only the completed one is free.
    let _free = BrokerLaunchSlot::claim().unwrap();
    assert!(BrokerLaunchSlot::claim().is_err());
}

/// The account encoder's first frame is fed only by an admitted startup
/// completion. A late completion reaches the real loop after locking; EOF
/// without bytes proves that the revoked start cannot feed even that frame.
fn assert_cancelled_completion(
    session: &mut HeadlessSession,
    capture: u64,
    cancel: Arc<seeddesk_wait::Flag>,
) {
    assert!(cancel.is_raised());
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    let (mut reader, mut writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let (sender, _) = session
        .hold_launch_completion(None, move |runtime, ()| {
            runtime.complete_pending_capture_start(capture, &cancel, move |_| {
                writer.write_all(b"first frame")?;
                Ok(())
            });
        })
        .unwrap();
    sender
        .send((BrokerLaunchSlot::claim().unwrap(), ()))
        .unwrap();
    session.settle();
    assert!(!session
        .runtime
        .pending_capture_starts
        .contains_key(&capture));
    assert_eq!(
        reader.read(&mut [0; 16]).unwrap(),
        0,
        "a revoked startup delivered a frame after the exclusive scene was applied"
    );
}

fn pending_capture(session: &mut HeadlessSession) -> Arc<seeddesk_wait::Flag> {
    let cancel = Arc::new(seeddesk_wait::Flag::new().unwrap());
    session
        .runtime
        .pending_capture_starts
        .insert(7, PendingCaptureStart::new(cancel.clone()));
    cancel
}

#[test]
fn pending_capture_cancellation_keeps_identity_and_pixel_custody_until_its_own_completion() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 800, 600)]);
    let cancelled = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let foreign = Arc::new(seeddesk_wait::Flag::new().unwrap());
    session
        .runtime
        .pending_capture_starts
        .insert(7, PendingCaptureStart::new(cancelled.clone()));
    session.runtime.stop_desktop_capture(7);
    assert!(cancelled.is_raised());
    assert!(session.runtime.pending_capture_starts.contains_key(&7));
    assert!(!session.runtime.take_pending_capture_start(7, &foreign));
    assert!(session.runtime.pending_capture_starts.contains_key(&7));
    assert!(session.runtime.take_pending_capture_start(7, &cancelled));
    session
        .runtime
        .pending_capture_starts
        .insert(7, PendingCaptureStart::new(foreign.clone()));
    assert!(
        !session.runtime.take_pending_capture_start(7, &cancelled),
        "a stale completion cannot remove a reused identity"
    );
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive,
        "Super+L must reach the lock transition before testing cancellation"
    );
    assert!(
        foreign.is_raised(),
        "locking must revoke startup as well as live capture"
    );
    assert_cancelled_completion(&mut session, 7, foreign);
}

#[test]
fn one_stop_action_cancels_every_admitted_capture_beyond_the_batch_queue_bound() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 800, 600)]);
    let admitted = (1..=MAX_DESKTOP_ACTIONS as u64 + 1)
        .map(|capture| {
            let cancelled = Arc::new(seeddesk_wait::Flag::new().unwrap());
            session
                .runtime
                .pending_capture_starts
                .insert(capture, PendingCaptureStart::new(cancelled.clone()));
            (capture, cancelled)
        })
        .collect::<Vec<_>>();
    let mut captures = admitted
        .iter()
        .map(|(capture, _)| *capture)
        .collect::<Vec<_>>();
    captures.extend([1, u64::MAX]);
    session.runtime.handle_desktop_action_with_resources(
        DesktopAction::StopDesktopCaptures { captures },
        &mut PreparedPreferenceWrite::untagged(),
        &mut PreparedExecutableResponse::empty(),
    );
    for (capture, cancelled) in admitted {
        assert!(cancelled.is_raised(), "capture {capture} was not revoked");
        assert!(session
            .runtime
            .pending_capture_starts
            .contains_key(&capture));
        assert!(session
            .runtime
            .take_pending_capture_start(capture, &cancelled));
    }
    assert!(session.runtime.pending_capture_starts.is_empty());
}

#[test]
fn an_event_lock_revokes_pending_capture_before_any_late_frame() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 800, 600)]);
    let cancel = pending_capture(&mut session);
    session.runtime.wayland.desktop_power.lock_required = true;
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::PowerChanged);
    session.settle();
    assert_cancelled_completion(&mut session, 7, cancel);
}

#[test]
fn an_exclusive_restore_revokes_pending_capture_before_any_late_frame() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 800, 600)]);
    let cancel = pending_capture(&mut session);
    let mut restored = session.runtime.wayland.desktop_snapshot();
    restored.appearance.scene_plane = ScenePlane::Exclusive;
    restored.appearance.lock_screen = true;
    session.runtime.apply_desktop_state(&restored);
    assert_cancelled_completion(&mut session, 7, cancel);
}

#[test]
fn pending_program_completions_retain_registry_custody_and_commit_only_on_a_loop_turn() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 800, 600)]);
    let registry = session.directory.path().join("pending-registry");
    fs::create_dir(&registry).unwrap();
    let observed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let completed = observed.clone();
    let (sender, _) = session
        .hold_launch_completion(Some(registry.clone()), move |runtime, result: usize| {
            assert!(runtime
                .pending_launch_registry_directories
                .iter()
                .any(|(_, path)| path.ends_with("pending-registry")));
            completed.store(result, Ordering::Release);
        })
        .unwrap();
    assert_eq!(observed.load(Ordering::Acquire), 0);
    assert_eq!(session.runtime.pending_launch_registry_directories.len(), 1);
    assert!(sender.send((BrokerLaunchSlot::claim().unwrap(), 7)).is_ok());
    assert_eq!(
        observed.load(Ordering::Acquire),
        0,
        "a worker must never commit state itself"
    );
    session.settle();
    assert_eq!(observed.load(Ordering::Acquire), 7);
    assert!(session
        .runtime
        .pending_launch_registry_directories
        .is_empty());
    drop(sender);
    let completed = observed.clone();
    let (abandoned, _) = session
        .hold_launch_completion::<usize>(Some(registry), move |_, _| {
            completed.store(99, Ordering::Release)
        })
        .unwrap();
    drop(abandoned);
    session.settle();
    assert_eq!(
        observed.load(Ordering::Acquire),
        7,
        "an abandoned worker must never commit"
    );
    assert!(session
        .runtime
        .pending_launch_registry_directories
        .is_empty());
}

/// The bus is a real kernel process. Temporarily withholding its registration
/// models the interval between account exec and the asynchronous completion.
#[test]
fn early_service_calls_wait_for_lineage_and_foreign_calls_never_borrow_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = private_bus::start_with_a_terminal();
    let launch = private_bus::launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let pid = u32::try_from(bus.process_id()).unwrap();
    let index = session
        .runtime
        .application_children
        .iter()
        .position(|child| child.child.id() == pid)
        .unwrap();
    let held = session.runtime.application_children.remove(index);
    assert!(session
        .runtime
        .application_identity_for_process(pid)
        .is_none());
    let (sender, token) = session
        .hold_launch_completion::<()>(None, |_, _| {})
        .unwrap();
    let call = |peer_pid| {
        let (caller, connection) = UnixStream::pair().unwrap();
        connection.set_nonblocking(true).unwrap();
        (
            caller,
            IncomingServiceCall {
                connection: connection.into(),
                peer_pid,
                delegated_pid: None,
                delegated_process: None,
                register_principal_relay: false,
                register_launch_bus: false,
                thread_authority: false,
                active_desktop: false,
                body: b"{}".to_vec(),
                descriptor: None,
            },
        )
    };
    let (_service_caller, service) = call(pid);
    let (_foreign_caller, foreign) = call(std::process::id());
    session.runtime.accept_desktop_service_request(service);
    session.runtime.accept_desktop_service_request(foreign);
    assert_eq!(session.runtime.startup_service_calls.len(), 2);
    assert!(session.runtime.desktop_service_requests.is_empty());
    session.runtime.resume_startup_service_calls(false);
    assert_eq!(session.runtime.startup_service_calls.len(), 2);
    // Commit the same held kernel root, never the caller's position in a queue.
    session.runtime.application_children.push(held);
    session
        .runtime
        .pending_launch_completions
        .retain(|pending| *pending != token);
    session.runtime.resume_startup_service_calls(false);
    assert!(session.runtime.startup_service_calls.is_empty());
    let admitted = &session.runtime.desktop_service_requests;
    assert_eq!(admitted.len(), 2);
    assert_eq!(admitted[0].application_id, "seedterm");
    assert_eq!(
        admitted[0].application_instance,
        DesktopApplicationInstance::Launch {
            serial: launch.serial
        }
    );
    assert_eq!(admitted[1].application_id, UNNAMED_APPLICATION);
    assert_ne!(
        admitted[1].application_instance,
        admitted[0].application_instance
    );
    // Cancellation releases a retained transport even with a later startup
    // still pending: each call snapshots only the starts it actually waited for.
    drop(sender);
    session.settle();
}

#[test]
fn cancelled_startups_release_calls_without_waiting_for_later_launches() {
    seeddesk_test_seal::seal_test!();
    let mut session = private_bus::start_with_a_terminal();
    let (first, _) = session
        .hold_launch_completion::<()>(None, |_, _| panic!("cancelled start committed"))
        .unwrap();
    let (_caller, connection) = UnixStream::pair().unwrap();
    connection.set_nonblocking(true).unwrap();
    session
        .runtime
        .accept_desktop_service_request(IncomingServiceCall {
            connection: connection.into(),
            peer_pid: std::process::id(),
            delegated_pid: None,
            delegated_process: None,
            register_principal_relay: false,
            register_launch_bus: false,
            thread_authority: false,
            active_desktop: false,
            body: b"{}".to_vec(),
            descriptor: None,
        });
    let (later, _) = session
        .hold_launch_completion::<()>(None, |_, _| {})
        .unwrap();
    assert_eq!(session.runtime.startup_service_calls.len(), 1);
    drop(first);
    session.settle();
    assert!(
        session.runtime.startup_service_calls.is_empty(),
        "an unrelated later launch extended the retained call's wait"
    );
    assert_eq!(session.runtime.pending_launch_completions.len(), 1);
    drop(later);
    session.settle();
}

#[test]
fn startup_call_capacity_uses_the_existing_service_transport_bound() {
    seeddesk_test_seal::seal_test!();
    let mut session = private_bus::start_with_a_terminal();
    let (sender, _) = session
        .hold_launch_completion::<()>(None, |_, _| {})
        .unwrap();
    let mut callers = Vec::new();
    for _ in 0..=MAX_DESKTOP_SERVICE_REQUESTS {
        let (caller, connection) = UnixStream::pair().unwrap();
        connection.set_nonblocking(true).unwrap();
        callers.push(caller);
        session
            .runtime
            .accept_desktop_service_request(IncomingServiceCall {
                connection: connection.into(),
                peer_pid: std::process::id(),
                delegated_pid: None,
                delegated_process: None,
                register_principal_relay: false,
                register_launch_bus: false,
                thread_authority: false,
                active_desktop: false,
                body: b"{}".to_vec(),
                descriptor: None,
            });
        assert!(
            session.runtime.startup_service_calls.len()
                + session.runtime.desktop_service_requests.len()
                <= MAX_DESKTOP_SERVICE_REQUESTS
        );
    }
    assert!(
        session.runtime.startup_service_calls.is_empty(),
        "capacity must use ordinary admission rather than a queue-specific refusal"
    );
    assert_eq!(
        session.runtime.desktop_service_requests.len(),
        MAX_DESKTOP_SERVICE_REQUESTS
    );
    assert!(session
        .runtime
        .desktop_service_requests
        .iter()
        .all(|call| call.application_id == UNNAMED_APPLICATION));
    drop(callers);
    drop(sender);
    session.settle();
}
