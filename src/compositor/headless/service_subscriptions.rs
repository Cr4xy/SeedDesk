//! Transport accounting is independent of the opaque service protocol. The
//! harness authenticates each named launch as it does for a probe connection;
//! controlled generation completions then drive the real broker's admission,
//! socket writes and retirement. No clock or peer thread decides an outcome.
use super::private_bus::launch_terminal;
use super::*;

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::seedterm())
            .application(launches::StandIn::file_explorer()),
    )
}

fn pending(session: &mut HeadlessSession, launch: &launches::StartedLaunch) -> (ServiceCall, u64) {
    let request = session.runtime.next_desktop_service_request;
    // Deliberately no feature body: policy's completion is controlled below.
    let call = session.controlled_desktop_service_as(launch, None);
    assert!(session
        .runtime
        .desktop_service_requests
        .iter()
        .any(|call| call.request == request));
    (call, request)
}

fn establish(session: &mut HeadlessSession, request: u64, call: &ServiceCall) {
    session.runtime.handle_desktop_action_with_resources(
        DesktopAction::EstablishDesktopServiceSubscription {
            request,
            body: b"initial".to_vec(),
        },
        &mut PreparedPreferenceWrite::untagged(),
        &mut PreparedExecutableResponse::empty(),
    );
    assert_eq!(session.answer(call), b"initial");
}

#[test]
fn replacement_revalidates_supported_streams_and_closes_unknown_exact_ids() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let first = launch_terminal(&mut session);
    let second = launch_terminal(&mut session);
    let (unknown, unknown_request) = pending(&mut session, &first);
    establish(&mut session, unknown_request, &unknown);
    let supported = session.call_desktop_service_as(
        &second,
        br#"{"service":"app_activation","version":1,"operation":"subscribe"}"#,
    );
    let ready = session.answer(&supported);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&ready).unwrap()["event"],
        "ready"
    );
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 2);
    let supported_request = session
        .runtime
        .desktop_service_requests
        .iter()
        .find(|call| {
            call.application_instance
                == DesktopApplicationInstance::Launch {
                    serial: second.serial,
                }
        })
        .unwrap()
        .request;
    let generation = session.generation_process_id();
    session.reload_canonical_generation("subscription replacement", "");
    session.wait_for(
        "all retained streams to be revalidated or closed",
        |session| {
            session.runtime.active_desktop_service_subscriptions() == 1
                && session
                    .runtime
                    .desktop_service_requests
                    .iter()
                    .all(|call| !call.subscription_needs_restore)
        },
    );
    assert_ne!(session.generation_process_id(), generation);
    assert!(desktop_service::connection_closed(&unknown.caller));
    assert_eq!(
        session.answer(&supported),
        ready,
        "the replacement supplies a fresh ready message"
    );
    assert_eq!(
        session.runtime.desktop_service_requests[0].request,
        supported_request
    );
    session
        .runtime
        .send_desktop_service_event(supported_request, b"still the same connection".to_vec());
    assert_eq!(session.answer(&supported), b"still the same connection");
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
}

#[test]
fn restore_fences_progress_and_only_same_id_establishment_keeps_the_lease() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let first = launch_terminal(&mut session);
    let second = launch_terminal(&mut session);
    let (first_call, first_request) = pending(&mut session, &first);
    let (second_call, second_request) = pending(&mut session, &second);
    establish(&mut session, first_request, &first_call);
    establish(&mut session, second_request, &second_call);
    for call in &mut session.runtime.desktop_service_requests {
        call.subscription_needs_restore = true;
    }
    session
        .runtime
        .send_desktop_service_event(first_request, b"stale progress".to_vec());
    assert!(
        !first_call.answered(),
        "ordinary progress cannot bypass the restore fence"
    );
    establish(&mut session, second_request, &second_call);
    session
        .runtime
        .finish_desktop_service_subscription_restore(first_request);
    assert!(desktop_service::connection_closed(&first_call.caller));
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 1);
    assert_eq!(
        session.runtime.desktop_service_requests[0].request, second_request,
        "acknowledging another ID cannot preserve the first lease"
    );
    session
        .runtime
        .send_desktop_service_event(second_request, b"fresh".to_vec());
    assert_eq!(session.answer(&second_call), b"fresh");
}

#[test]
fn a_failed_generation_retires_streams_and_recovery_cannot_resurrect_them() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = launch_terminal(&mut session);
    session.expect_generation_failures();
    session.spend_automatic_recovery_budget();
    let (call, request) = pending(&mut session, &launch);
    establish(&mut session, request, &call);
    session.kill_generation();
    session.wait_for("the killed worker to exit", |session| {
        session
            .runtime
            .wayland
            .desktop
            .try_wait()
            .unwrap()
            .is_some()
    });
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::StateChanged);
    session.wait_for("the broker to observe its failed generation", |session| {
        session.runtime.wayland.desktop_error.is_some()
            && session.runtime.desktop_recovery.is_none()
    });
    session.runtime.maintain_desktop_service_requests();
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 0);
    assert!(desktop_service::connection_closed(&call.caller));
    assert!(session
        .runtime
        .desktop_service_requests
        .iter()
        .all(|call| call.transport_retired));
    session.reload_canonical_generation("subscription recovery", "");
    session.wait_for(
        "retired ownership records to reach the recovered generation",
        |session| session.runtime.desktop_service_requests.is_empty(),
    );
    let (fresh, fresh_request) = pending(&mut session, &launch);
    establish(&mut session, fresh_request, &fresh);
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 1);
}

#[test]
fn more_than_sixteen_independent_subscriptions_leave_a_real_question_admissible() {
    seeddesk_test_seal::seal_test!();
    use super::file_chooser::{entry, files, path_value, Asking, Chooser};
    use crate::dbus::Value;
    let mut session = start();
    let mut watches = Vec::new();
    for _ in 0..20 {
        let launch = launch_terminal(&mut session);
        let (call, request) = pending(&mut session, &launch);
        establish(&mut session, request, &call);
        watches.push((launch, call, request));
    }
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 20);
    assert_eq!(session.runtime.pending_desktop_service_requests(), 0);
    let owners = session
        .runtime
        .desktop_service_requests
        .iter()
        .map(|call| call.application_instance)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        owners.len(),
        20,
        "these are distinct authenticated launch scopes"
    );

    let files = files(&session);
    let bus = session.private_bus_without_document_services(&watches[0].0);
    let mut asking = Asking::new(bus.client());
    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Question beside standing watches",
        vec![
            entry("directory", Value::Bool(true)),
            entry("current_folder", path_value(&files.folder)),
        ],
    );
    let chooser = Chooser::started(&mut session, before, &files.folder);
    assert_eq!(
        chooser.claim(&mut session)["title"],
        "Question beside standing watches"
    );
    assert_eq!(session.runtime.pending_desktop_service_requests(), 1);
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 20);
    chooser.choose(&mut session, &[&files.folder], &[], 0);
    assert_eq!(asking.response(&mut session, &request).0, 0);
    assert_eq!(session.runtime.pending_desktop_service_requests(), 0);
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 20);
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
}

#[test]
fn progress_stays_pending_and_both_capacities_remain_exact() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.runtime.desktop_service_limits.subscriptions = 2;
    let launch = launch_terminal(&mut session);
    let calls = (0..MAX_DESKTOP_SERVICE_REQUESTS)
        .map(|_| pending(&mut session, &launch))
        .collect::<Vec<_>>();
    for (call, request) in &calls {
        session
            .runtime
            .send_desktop_service_event(*request, b"progress".to_vec());
        assert_eq!(session.answer(call), b"progress");
    }
    assert_eq!(
        session.runtime.pending_desktop_service_requests(),
        MAX_DESKTOP_SERVICE_REQUESTS
    );
    let refused = session.controlled_desktop_service_as(&launch, None);
    assert!(desktop_service::connection_closed(&refused.caller));
    assert_eq!(
        session.runtime.desktop_service_requests.len(),
        MAX_DESKTOP_SERVICE_REQUESTS
    );

    establish(&mut session, calls[0].1, &calls[0].0);
    establish(&mut session, calls[0].1, &calls[0].0);
    assert_eq!(
        session.runtime.active_desktop_service_subscriptions(),
        1,
        "repeated establishment takes no second lease"
    );
    assert_eq!(
        session.runtime.pending_desktop_service_requests(),
        MAX_DESKTOP_SERVICE_REQUESTS - 1
    );
    let (extra, extra_request) = pending(&mut session, &launch);
    assert_eq!(
        session.runtime.pending_desktop_service_requests(),
        MAX_DESKTOP_SERVICE_REQUESTS
    );
    establish(&mut session, calls[1].1, &calls[1].0);
    session
        .runtime
        .establish_desktop_service_subscription(extra_request, b"capacity refused".to_vec());
    assert!(desktop_service::connection_closed(&extra.caller));
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 2);
    assert_eq!(
        session.runtime.pending_desktop_service_requests(),
        MAX_DESKTOP_SERVICE_REQUESTS - 2
    );
    let (_new_a, _) = pending(&mut session, &launch);
    let (_new_b, _) = pending(&mut session, &launch);
    assert_eq!(
        session.runtime.pending_desktop_service_requests(),
        MAX_DESKTOP_SERVICE_REQUESTS
    );
}

#[test]
fn cancellation_and_exact_owner_closure_release_only_their_subscription_leases() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.runtime.desktop_service_limits.subscriptions = 2;
    let first = launch_terminal(&mut session);
    let second = launch_terminal(&mut session);
    let (first_call, first_request) = pending(&mut session, &first);
    let (second_call, second_request) = pending(&mut session, &second);
    establish(&mut session, first_request, &first_call);
    establish(&mut session, second_request, &second_call);
    // Cancellation ends the socket itself, even when another fork-like copy
    // of its descriptor remains open.
    let inherited = first_call.caller.try_clone().unwrap();
    drop(first_call);
    session.settle();
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 1);
    let (replacement, replacement_request) = pending(&mut session, &first);
    establish(&mut session, replacement_request, &replacement);
    session.runtime.close_desktop_service_requests_for_instance(
        DesktopApplicationInstance::Launch {
            serial: second.serial,
        },
    );
    assert!(desktop_service::connection_closed(&second_call.caller));
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 1);
    assert_eq!(
        session.runtime.desktop_service_requests[0].request,
        replacement_request
    );
    session
        .runtime
        .send_desktop_service_event(replacement_request, b"still owned".to_vec());
    assert_eq!(session.answer(&replacement), b"still owned");
    session
        .runtime
        .answer_desktop_service_request(replacement_request, b"finished".to_vec());
    assert_eq!(session.answer(&replacement), b"finished");
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 0);
    drop(inherited);
}

#[test]
fn backpressure_and_invalid_establishment_release_capacity_without_retaining_resources() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.runtime.desktop_service_limits.subscriptions = 1;
    let launch = launch_terminal(&mut session);
    let (call, request) = pending(&mut session, &launch);
    establish(&mut session, request, &call);
    let connection = &session.runtime.desktop_service_requests[0].connection;
    let bytes: libc::c_int = 4096;
    // SAFETY: one live socket and exactly the initialized option value.
    assert_eq!(
        unsafe {
            libc::setsockopt(
                connection.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw const bytes).cast(),
                std::mem::size_of_val(&bytes) as libc::socklen_t,
            )
        },
        0
    );
    // At most twice the requested buffer plus per-packet bookkeeping fits.
    // No peer reads until after this sequence, so scheduling cannot affect it.
    for _ in 0..10 {
        session
            .runtime
            .send_desktop_service_event(request, vec![0; 1024]);
    }
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 0);
    assert!(session.runtime.desktop_service_requests.is_empty());
    let (new, new_request) = pending(&mut session, &launch);
    session.runtime.establish_desktop_service_subscription(
        new_request,
        vec![0; MAX_DESKTOP_SERVICE_MESSAGE_BYTES + 1],
    );
    assert!(desktop_service::connection_closed(&new.caller));
    assert!(session.runtime.desktop_service_requests.is_empty());
    let descriptor = File::open("/dev/null").unwrap().into();
    let request = session.runtime.next_desktop_service_request;
    let with_descriptor = session.controlled_desktop_service_as(&launch, Some(descriptor));
    session
        .runtime
        .establish_desktop_service_subscription(request, b"not a passive stream".to_vec());
    assert!(desktop_service::connection_closed(&with_descriptor.caller));
    assert!(session.runtime.desktop_service_requests.is_empty());
    let (new, new_request) = pending(&mut session, &launch);
    establish(&mut session, new_request, &new);
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 1);
}
