//! Deterministic filesystem/fake-observation checks. No service is executed.

use super::*;
use crate::test_harness::{
    destination as make_destination, provider_id as make_provider, req,
    resolve_reservation as resolve_fixture_retention, server_offer, FixtureReservation,
};
use seeddesk_app_services::test_support::Directory;
use std::{
    io::{Read, Seek, SeekFrom},
    os::unix::{fs::symlink, process::ExitStatusExt},
};

struct Fixture {
    _directory: Directory,
    root: File,
    spec: Option<LaunchSpec>,
}

impl Fixture {
    fn new() -> Self {
        let directory = Directory::new("obex-owned-provider");
        let parent = directory.join("private");
        fs::create_dir(&parent).unwrap();
        let parent_file = absolute_directory(&parent).unwrap();
        fchmod(&parent_file, Mode::from_raw_mode(0o700)).unwrap();
        let spec = LaunchSpec::prepare(&parent, req(71, 1)).unwrap();
        Self {
            root: spec.root.file.try_clone().unwrap(),
            spec: Some(spec),
            _directory: directory,
        }
    }

    fn spec(&self) -> &LaunchSpec {
        self.spec.as_ref().unwrap()
    }

    fn provider(&mut self) -> OwnedProvider {
        let mut provider = OwnedProvider::new(self.spec.take().unwrap());
        provider.observe_owner(provider_id()).unwrap();
        provider
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Test scratch owns all its payloads. Restore access for the shared
        // scratch cleaner, including when a failed assertion unwinds.
        let _ = fchmod(&self.root, Mode::from_raw_mode(0o700));
    }
}

fn provider_id() -> ProviderId {
    make_provider(7, ":1.30")
}

fn offer() -> IncomingOffer {
    server_offer(
        req(72, 3),
        provider_id(),
        make_provider(8, ":1.2"),
        req(71, 2),
        "report.txt",
    )
}

fn destination() -> Destination {
    make_destination(8, 9, 10, "approved.txt")
}

fn receive_bytes(stage: &ReceiveStage, bytes: &[u8]) {
    // These are the inspected provider's file-open flags, acting on the
    // fixture's actual filesystem. This is not proof of daemon behavior.
    let mut file: File = openat(
        &stage.directory,
        PAYLOAD,
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .unwrap()
    .into();
    file.write_all(bytes).unwrap();
}

fn read_file(mut file: File) -> Vec<u8> {
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    bytes
}

fn closed_retention_fixture(fixture: &mut Fixture) -> (OwnedProvider, ClosedStage) {
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"received bytes");
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let closed = provider.close_stage(&stage).unwrap();
    drop(stage);
    closed
        .bind_recovery_stage(&StageId {
            lease: 121,
            device: closed.identity().device,
            inode: closed.identity().inode,
            bytes: closed.bytes,
        })
        .unwrap();
    (provider, closed)
}

const RETENTION_MSG: &str = "controlled retained recovery reservation";

#[test]
fn retained_reservation_refusal_keeps_caps_and_retry_resumes_keep_or_discard() {
    for keep in [true, false] {
        let mut fixture = Fixture::new();
        let (mut provider, mut closed) = closed_retention_fixture(&mut fixture);
        let original_fd = closed.payload().as_raw_fd();
        let original_identity = closed.identity();
        if keep {
            unlinkat(
                closed.source_directory(),
                closed.source_name(),
                AtFlags::empty(),
            )
            .unwrap();
        }
        let reservation = seeddesk_atomic_file::PublishDirectory::from_file(
            closed.stage.parent.try_clone().unwrap(),
        )
        .unwrap()
        .stage()
        .unwrap();
        let held_fd = reservation.file().as_raw_fd();
        let held_identity = reservation.file_identity();
        let mut foreign: File = openat(
            reservation.stage_directory(),
            "foreign",
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .unwrap()
        .into();
        foreign.write_all(b"keep this entry").unwrap();
        drop(foreign);
        closed.retention_failure = Some(io::Error::other(FixtureReservation(
            reservation,
            RETENTION_MSG,
        )));
        let refused = if keep {
            closed
                .retention_step_with(resolve_fixture_retention)
                .map(|_| ())
        } else {
            closed.discard_with(resolve_fixture_retention)
        };
        assert!(refused.is_err());
        let retained = closed.retention_failure.as_ref().unwrap();
        assert_eq!(
            retained.to_string(),
            "controlled retained recovery reservation"
        );
        let reservation = &retained
            .get_ref()
            .unwrap()
            .downcast_ref::<FixtureReservation>()
            .unwrap()
            .0;
        assert_eq!(reservation.file().as_raw_fd(), held_fd);
        assert_eq!(reservation.file_identity(), held_identity);
        assert_eq!(reservation.file().metadata().unwrap().len(), 0);
        let foreign: File = openat(
            reservation.stage_directory(),
            "foreign",
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
        .into();
        assert_eq!(read_file(foreign), b"keep this entry");
        assert_eq!(closed.payload().as_raw_fd(), original_fd);
        assert_eq!(closed.identity(), original_identity);
        assert_eq!(read_file(closed.held_file().unwrap()), b"received bytes");
        assert!(closed.payload_present && closed.directory_present);
        assert!(closed.retention.is_none());
        unlinkat(reservation.stage_directory(), "foreign", AtFlags::empty()).unwrap();
        if keep {
            let super::super::recovery::RetentionProgress::Durable(receipt) = closed
                .retention_step_with(resolve_fixture_retention)
                .unwrap()
            else {
                panic!("the complete fixture fits one bounded Keep turn");
            };
            assert_ne!(receipt.identity(), original_identity);
            assert_eq!(receipt.bytes(), closed.bytes);
            assert_eq!(read_file(closed.held_file().unwrap()), b"received bytes");
            assert!(closed.retention.is_some());
        } else {
            closed.discard_with(resolve_fixture_retention).unwrap();
            assert!(closed.disposition_durable);
        }
        assert!(closed.retention_failure.is_none());
        closed.discard().unwrap();
        closed.discard().unwrap();
        provider.settle().unwrap();
    }
}

#[test]
fn unknown_retention_failure_survives_production_keep_and_discard_retries() {
    let mut fixture = Fixture::new();
    let (mut provider, mut closed) = closed_retention_fixture(&mut fixture);
    let reservation =
        seeddesk_atomic_file::PublishDirectory::from_file(closed.stage.parent.try_clone().unwrap())
            .unwrap()
            .stage()
            .unwrap();
    let held_fd = reservation.file().as_raw_fd();
    let held_identity = reservation.file_identity();
    closed.retention_failure = Some(io::Error::other(FixtureReservation(
        reservation,
        RETENTION_MSG,
    )));
    for _ in 0..2 {
        assert!(closed.retention_step().is_err());
        assert!(closed.discard().is_err());
        let retained = closed
            .retention_failure
            .as_ref()
            .unwrap()
            .get_ref()
            .unwrap()
            .downcast_ref::<FixtureReservation>()
            .unwrap();
        assert_eq!(retained.0.file().as_raw_fd(), held_fd);
        assert_eq!(retained.0.file_identity(), held_identity);
        assert_eq!(retained.0.file().metadata().unwrap().nlink(), 1);
        assert_eq!(read_file(closed.held_file().unwrap()), b"received bytes");
        assert!(closed.payload_present && closed.directory_present);
        assert!(!closed.disposition_durable);
    }
    closed.discard_with(resolve_fixture_retention).unwrap();
    assert!(closed.retention_failure.is_none());
    provider.settle().unwrap();
}

fn selected_binding() -> ServiceBinding {
    ServiceBinding {
        bus_id: "a".repeat(32),
        owner: ":1.2".into(),
    }
}

#[test]
fn cancelled_exchange_job_never_acquires_native_or_storage_authority() {
    let launch = RequestId {
        owner: 71,
        serial: 6,
    };
    assert!(prepare_exchange(
        launch,
        ServiceBinding {
            bus_id: String::new(),
            owner: ":1.2".into()
        }
    )
    .is_err());
    let job = prepare_exchange(launch, selected_binding()).unwrap();
    job.cancel();
    assert!(job.run().is_err());
    assert!(matches!(job.status(), NativeWorkStatus::Failed { .. }));
    match job.take().unwrap() {
        LaunchOutcome::Failed { owner, .. } => assert!(owner.is_none()),
        LaunchOutcome::Ready(_) => panic!("cancelled job cannot admit an exchange"),
    }
    assert_eq!(job.status(), NativeWorkStatus::Taken);
    assert!(job.take().is_err());
}

#[test]
fn failed_preowner_job_keeps_actual_scaffold_until_exact_cleanup_succeeds() {
    let scratch = Directory::new("obex-partial-launch");
    let base = absolute_directory(&scratch.path).unwrap();
    fchmod(&base, Mode::from_raw_mode(0o700)).unwrap();
    let launch = RequestId {
        owner: 71,
        serial: 7,
    };
    let mut partial = PendingLaunchSpec::new(&scratch.path, launch).unwrap();
    partial
        .scope
        .create(
            &partial.parent,
            OsStr::new(&partial.scope_name),
            partial.uid,
        )
        .unwrap();
    let retained = partial.scope.file().unwrap().as_raw_fd();
    let mut foreign: File = openat(
        partial.scope.file().unwrap(),
        "unresolved",
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .unwrap()
    .into();
    foreign.write_all(b"retain this entry").unwrap();
    drop(foreign);
    let job = prepare_exchange(launch, selected_binding()).unwrap();
    {
        let mut state = job.job.lock().unwrap();
        state.partial = Some(partial);
        state.error = Some("controlled partial preparation error".into());
        state.status = NativeWorkStatus::Failed {
            reason: state.error.clone().unwrap(),
        };
    }
    assert!(job.run().is_err());
    assert!(job.take().is_err());
    {
        let state = job.job.lock().unwrap();
        let partial = state.partial.as_ref().unwrap();
        assert_eq!(partial.scope.file().unwrap().as_raw_fd(), retained);
        assert!(state.owner.is_none());
        let entry: File = openat(
            partial.scope.file().unwrap(),
            "unresolved",
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
        .into();
        assert_eq!(read_file(entry), b"retain this entry");
        unlinkat(
            partial.scope.file().unwrap(),
            "unresolved",
            AtFlags::empty(),
        )
        .unwrap();
    }
    assert!(
        job.run().is_err(),
        "cleanup retry preserves the original launch failure"
    );
    assert!(matches!(
        job.take().unwrap(),
        LaunchOutcome::Failed { owner: None, .. }
    ));
    assert!(!scratch.join("obex-47-7").exists());
}

#[test]
fn prepared_scaffold_without_daemon_can_retire_every_held_entry_and_cache_result() {
    let scratch = Directory::new("obex-prepared-scaffold");
    let base = absolute_directory(&scratch.path).unwrap();
    fchmod(&base, Mode::from_raw_mode(0o700)).unwrap();
    let mut partial = PendingLaunchSpec::new(
        &scratch.path,
        RequestId {
            owner: 71,
            serial: 8,
        },
    )
    .unwrap();
    let spec = partial.build().unwrap();
    let _root = ControlledRoot(spec.root.file.try_clone().unwrap());
    spec.verify().unwrap();
    let config = fs::read_to_string(spec.path.join("bus.conf")).unwrap();
    assert_eq!(config.matches("<listen>").count(), 1);
    assert!(config.contains(&format!("<listen>{}</listen>", spec.bus_address())));
    assert_eq!(spec.root.file.metadata().unwrap().mode() & 0o7777, 0o500);
    assert_eq!(spec.root.staging.metadata().unwrap().mode() & 0o7777, 0o700);
    let scope_name = partial.scope_name.clone();
    drop(spec);
    partial.cleanup().unwrap();
    assert!(
        partial.scope.retired
            && partial.root.retired
            && partial.staging.retired
            && partial.bus.retired
            && partial.custody.retired
    );
    assert!(
        partial.scope.file.is_none()
            && partial.root.file.is_none()
            && partial.staging.file.is_none()
    );
    assert!(
        partial.claiming.is_none()
            && partial.config.is_none()
            && partial.lease.is_none()
            && partial.recovery.is_none()
    );
    mkdirat(&base, scope_name.as_str(), Mode::from_raw_mode(0o700)).unwrap();
    partial.cleanup().unwrap();
    assert!(scratch.join(scope_name).is_dir());
}

#[test]
fn scaffold_missing_names_do_not_retire_moved_held_objects() {
    for entry in ["root", "staging", "bus", "bus.conf", "scope"] {
        let fixture = Fixture::new();
        let spec = fixture.spec();
        let (parent, name, held, kind) = match entry {
            "root" => (
                &spec.scope,
                OsStr::new(ROOT),
                &spec.root.file,
                FileType::Directory,
            ),
            "staging" => {
                fchmod(&spec.root.file, Mode::from_raw_mode(0o700)).unwrap();
                (
                    &spec.root.file,
                    OsStr::new(STAGING),
                    &spec.root.staging,
                    FileType::Directory,
                )
            }
            "bus" => (
                &spec.scope,
                OsStr::new("bus"),
                &spec.bus,
                FileType::Directory,
            ),
            "bus.conf" => (
                &spec.scope,
                OsStr::new("bus.conf"),
                &spec.config,
                FileType::RegularFile,
            ),
            _ => (
                &spec.parent,
                OsStr::new(&spec.scope_name),
                &spec.scope,
                FileType::Directory,
            ),
        };
        let original = FileIdentity::of(&held.metadata().unwrap());
        rustix::fs::renameat(parent, name, parent, "moved-held-entry").unwrap();
        assert!(
            spec.remove_empty().is_err(),
            "missing {entry} is not retirement"
        );
        assert!(original.retired(held, kind).is_err());
        if entry == "staging" {
            fchmod(&spec.root.file, Mode::from_raw_mode(0o700)).unwrap();
        }
        rustix::fs::renameat(parent, "moved-held-entry", parent, name).unwrap();
        spec.remove_empty().unwrap();
        original.retired(held, kind).unwrap();
        spec.remove_empty().unwrap();
    }
}

#[test]
fn scaffold_postunlink_checks_same_held_directory_and_preserves_retry_custody() {
    let fixture = Fixture::new();
    let spec = fixture.spec();
    let original = spec.root.staging_identity;
    let mut substituted = false;
    assert!(spec
        .root
        .remove_empty_with(&spec.scope, |parent, name, flags| {
            if name == OsStr::new(STAGING) && !substituted {
                rustix::fs::renameat(parent, name, &spec.scope, "moved-staging")?;
                mkdirat(parent, name, Mode::from_raw_mode(0o700))?;
                substituted = true;
            }
            unlinkat(parent, name, flags).map_err(Into::into)
        })
        .is_err());
    assert!(substituted);
    assert_eq!(
        FileIdentity::of(&spec.root.staging.metadata().unwrap()),
        original
    );
    assert!(spec.root.staging.metadata().unwrap().nlink() > 0);
    assert!(spec.root.file.metadata().unwrap().nlink() > 0);
    fchmod(&spec.root.file, Mode::from_raw_mode(0o700)).unwrap();
    rustix::fs::renameat(&spec.scope, "moved-staging", &spec.root.file, STAGING).unwrap();
    spec.root.remove_empty(&spec.scope).unwrap();
    original
        .retired(&spec.root.staging, FileType::Directory)
        .unwrap();
    // A later reused name is not re-adopted by the cached held receipt.
    mkdirat(&spec.scope, ROOT, Mode::from_raw_mode(0o700)).unwrap();
    spec.root.remove_empty(&spec.scope).unwrap();
    assert!(spec.path.join(ROOT).is_dir());
    unlinkat(&spec.scope, ROOT, AtFlags::REMOVEDIR).unwrap();
    spec.remove_empty().unwrap();
}

#[test]
fn captured_bus_socket_needs_held_retirement_and_then_releases_its_anchor() {
    let fixture = Fixture::new();
    let spec = fixture.spec();
    let listener = std::os::unix::net::UnixListener::bind(&spec.socket).unwrap();
    let file: File = openat(
        &spec.bus,
        "socket",
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap()
    .into();
    let identity = FileIdentity::of(&file.metadata().unwrap());
    *spec.socket_cleanup.lock().unwrap() = SocketCleanup::Held {
        file,
        identity: Some(identity),
    };
    drop(listener); // Controlled exact close, no daemon or process was used.
    rustix::fs::renameat(&spec.bus, "socket", &spec.bus, "moved-socket").unwrap();
    assert!(spec.remove_bus().is_err());
    {
        let anchor = spec.socket_cleanup.lock().unwrap();
        let SocketCleanup::Held { file, .. } = &*anchor else {
            panic!("unresolved socket lost its held anchor")
        };
        assert!(identity.retired(file, FileType::Socket).is_err());
    }
    rustix::fs::renameat(&spec.bus, "moved-socket", &spec.bus, "socket").unwrap();
    spec.remove_bus().unwrap();
    assert!(matches!(
        *spec.socket_cleanup.lock().unwrap(),
        SocketCleanup::Retired
    ));
    spec.remove_bus().unwrap();
    spec.remove_empty().unwrap();
}

#[test]
fn a_regular_file_at_the_socket_name_never_becomes_a_socket_retirement_receipt() {
    let fixture = Fixture::new();
    let spec = fixture.spec();
    seeddesk_atomic_file::write(&spec.socket, b"unexpected file").unwrap();
    assert!(spec.remove_bus().is_err());
    let identity = {
        let anchor = spec.socket_cleanup.lock().unwrap();
        let SocketCleanup::Held {
            file,
            identity: None,
        } = &*anchor
        else {
            panic!("the unknown socket entry lost its actual held object")
        };
        let metadata = file.metadata().unwrap();
        assert!(metadata.is_file());
        assert!(metadata.nlink() > 0);
        FileIdentity::of(&metadata)
    };
    fs::remove_file(&spec.socket).unwrap();
    assert!(spec.remove_bus().is_err());
    let anchor = spec.socket_cleanup.lock().unwrap();
    let SocketCleanup::Held {
        file,
        identity: None,
    } = &*anchor
    else {
        panic!("a missing pathname cannot prove socket retirement")
    };
    assert_eq!(FileIdentity::of(&file.metadata().unwrap()), identity);
    assert_eq!(file.metadata().unwrap().nlink(), 0);
}

#[test]
fn installed_image_policy_refuses_privilege_and_unknown_capability_facts() {
    assert!(installed_image_mode(true, 0, 0o100755).is_ok());
    for (regular, uid, mode) in [
        (false, 0, 0o100755),
        (true, 1000, 0o100755),
        (true, 0, 0o100775),
        (true, 0, 0o100757),
        (true, 0, 0o104755),
        (true, 0, 0o102755),
    ] {
        assert!(installed_image_mode(regular, uid, mode).is_err());
    }
    assert!(no_file_capabilities(Err(rustix::io::Errno::NODATA)).is_ok());
    for observation in [
        Ok(0),
        Ok(20),
        Err(rustix::io::Errno::ACCESS),
        Err(rustix::io::Errno::NOTSUP),
        Err(rustix::io::Errno::IO),
    ] {
        assert!(no_file_capabilities(observation).is_err());
    }
}

#[test]
fn owner_monitor_accepts_only_exact_daemon_signal_shape() {
    let mut signal = dbus::Message::call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameOwnerChanged",
        vec![
            dbus::Value::Str("org.bluez".into()),
            dbus::Value::Str(":1.2".into()),
            dbus::Value::Str(String::new()),
        ],
    );
    signal.kind = dbus::MESSAGE_TYPE_SIGNAL;
    signal.sender = Some("org.freedesktop.DBus".into());
    assert_eq!(
        owner_change(&signal, "org.bluez").unwrap(),
        Some((":1.2", ""))
    );
    assert!(owner_change(&signal, "org.bluez.obex").unwrap().is_none());
    signal.sender = Some(":1.99".into());
    assert!(owner_change(&signal, "org.bluez").unwrap().is_none());
    signal.sender = Some("org.freedesktop.DBus".into());
    signal.body.pop();
    assert!(owner_change(&signal, "org.bluez").is_err());
}

#[test]
fn plain_retention_reservation_error_does_not_poison_keep_or_discard() {
    for keep in [false, true] {
        let mut fixture = Fixture::new();
        let (mut provider, mut closed) = closed_retention_fixture(&mut fixture);
        unlinkat(
            closed.source_directory(),
            closed.source_name(),
            AtFlags::empty(),
        )
        .unwrap();
        let original = closed.payload().as_raw_fd();
        let mut attempts = 0;
        assert!(closed
            .retention_step_with_reserve(ClosedStage::cleanup_retention_reservation, |_| {
                attempts += 1;
                Err(io::Error::other("controlled preownership resource failure"))
            },)
            .is_err());
        assert_eq!(attempts, 1);
        assert!(closed.retention_failure.is_none());
        assert!(closed.retention.is_none());
        assert_eq!(closed.payload().as_raw_fd(), original);
        assert_eq!(read_file(closed.held_file().unwrap()), b"received bytes");
        if keep {
            assert!(matches!(
                closed.retention_step().unwrap(),
                super::super::recovery::RetentionProgress::Durable(_)
            ));
        }
        closed.discard().unwrap();
        provider.settle().unwrap();
    }
}

#[test]
fn launch_commands_select_only_the_owned_bus_and_installed_provider() {
    let fixture = Fixture::new();
    let spec = fixture.spec();
    let bus = spec.bus_command();
    assert_eq!(bus.executable, BUS_EXECUTABLE);
    let args: Vec<_> = bus.arguments.iter().map(OsString::as_os_str).collect();
    assert_eq!(args[0], "--nofork");
    assert_eq!(args[1], "--nopidfile");
    assert!(args[2].as_bytes().starts_with(b"--config-file="));
    assert_eq!(
        args[3],
        OsStr::new(&format!("--address={}", spec.bus_address()))
    );
    assert_eq!(args[4], "--print-address=1");
    assert_eq!(args.len(), 5);
    let config = fs::read_to_string(spec.path.join("bus.conf")).unwrap();
    assert_eq!(config.matches("<listen>").count(), 1);
    assert!(config.contains(&format!("<listen>{}</listen>", spec.bus_address())));
    assert!(!config.contains("servicedir"));
    assert!(!config.contains("include"));
    assert!(!config.contains("systemd"));
    assert!(config.contains("<auth>EXTERNAL</auth>"));

    let provider = spec.provider_command(OBEX_EXECUTABLES[1]).unwrap();
    assert_eq!(provider.executable, OBEX_EXECUTABLES[1]);
    assert_eq!(
        provider
            .arguments
            .iter()
            .map(OsString::as_os_str)
            .collect::<Vec<_>>(),
        [
            OsStr::new("--nodetach"),
            OsStr::new("--root"),
            spec.root.path.as_os_str(),
            OsStr::new("--plugin=opp,filesystem,bluetooth"),
            OsStr::new("--debug=obexd/plugins/bluetooth.c"),
        ]
    );
    assert!(provider
        .environment
        .contains(&("DBUS_SESSION_BUS_ADDRESS", spec.bus_address().into())));
    assert!(provider.environment.contains(&(
        "DBUS_SYSTEM_BUS_ADDRESS",
        "unix:path=/run/dbus/system_bus_socket".into()
    )));
    assert!(provider.command().is_ok());
    assert!(bus.command().is_ok());
}

#[test]
fn provider_image_is_the_first_installed_candidate_in_preference_order() {
    fn attempt(
        installed: &[&str],
        refused_paths: &[&str],
    ) -> (io::Result<&'static str>, Vec<&'static str>) {
        let mut tried = Vec::new();
        let result = first_installed(&OBEX_EXECUTABLES, |candidate| {
            tried.push(candidate);
            if refused_paths.contains(&candidate) {
                Err(refused("The installed executable is not trusted."))
            } else if installed.contains(&candidate) {
                Ok(candidate)
            } else {
                Err(io::ErrorKind::NotFound.into())
            }
        });
        (result, tried)
    }
    let [libexec, lib] = OBEX_EXECUTABLES;
    assert_eq!(libexec, "/usr/libexec/bluetooth/obexd");
    assert_eq!(lib, "/usr/lib/bluetooth/obexd");

    let (chosen, tried) = attempt(&[libexec, lib], &[]);
    assert_eq!(chosen.unwrap(), libexec);
    assert_eq!(tried, [libexec]);

    let (chosen, tried) = attempt(&[lib], &[]);
    assert_eq!(chosen.unwrap(), lib);
    assert_eq!(tried, [libexec, lib]);

    // An installed but untrusted image refuses instead of trying the next.
    let (chosen, tried) = attempt(&[lib], &[libexec]);
    assert_eq!(chosen.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(tried, [libexec]);

    let (chosen, tried) = attempt(&[], &[]);
    let missing = chosen.unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    assert!(missing
        .to_string()
        .contains("Install the bluez-obex package"));
    assert_eq!(tried, [libexec, lib]);
}

#[test]
fn root_denies_default_create_and_directory_truncation_but_nested_stage_is_writable() {
    let mut fixture = Fixture::new();
    let provider = fixture.provider();
    let runtime = provider.runtime();
    let observed = runtime.spec.probe_guard().unwrap();
    assert_eq!(observed.root, runtime.spec.root.identity);
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"received bytes");
    assert_eq!(stage.held_metadata().unwrap().len(), 14);

    assert_eq!(
        openat(
            &runtime.spec.root.file,
            "report.txt",
            OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC,
            Mode::from_raw_mode(0o600),
        )
        .unwrap_err(),
        rustix::io::Errno::ACCESS
    );
    assert!(openat(
        &runtime.spec.root.file,
        STAGING,
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC,
        Mode::from_raw_mode(0o600),
    )
    .is_err());
    assert_eq!(
        read_file(stage.file.try_clone().unwrap()),
        b"received bytes"
    );
    drop(provider);
    owned_work::finish_retirements_for_test();
    assert!(
        stage.provider_path().is_file(),
        "shutdown must preserve received data"
    );
}

#[test]
fn unexpected_root_leaf_and_symlink_refuse_provider_launch_without_truncating_data() {
    let fixture = Fixture::new();
    let spec = fixture.spec();
    fchmod(&spec.root.file, Mode::from_raw_mode(0o700)).unwrap();
    let outside = spec.path.join("keep.txt");
    seeddesk_atomic_file::write(&outside, b"keep me").unwrap();
    symlink(&outside, spec.root.path.join("report.txt")).unwrap();
    fchmod(&spec.root.file, Mode::from_raw_mode(0o500)).unwrap();
    assert!(spec.provider_command(OBEX_EXECUTABLES[0]).is_err());
    assert!(spec.probe_guard().is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"keep me");
}

#[test]
fn root_replacement_is_not_authority_for_the_new_path() {
    let fixture = Fixture::new();
    let spec = fixture.spec();
    let moved = spec.path.join("retained-root");
    fs::rename(&spec.root.path, &moved).unwrap();
    fs::create_dir(&spec.root.path).unwrap();
    assert!(spec.provider_command(OBEX_EXECUTABLES[0]).is_err());
    assert!(spec.probe_guard().is_err());
    assert_eq!(
        FileIdentity::of(&spec.root.file.metadata().unwrap()),
        spec.root.identity
    );
    assert!(moved.join(STAGING).is_dir());
}

#[test]
fn repeated_authorization_does_not_truncate_the_previous_stage() {
    let mut fixture = Fixture::new();
    let provider = fixture.provider();
    let first = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&first, b"first file");
    assert!(provider.stage(&offer(), &destination()).is_err());
    assert_eq!(read_file(first.file.try_clone().unwrap()), b"first file");

    let mut next_offer = offer();
    next_offer.authorization_serial += 1;
    next_offer.transfer.incarnation += 1;
    let next = provider.stage(&next_offer, &destination()).unwrap();
    assert_ne!(first.identity(), next.identity());
    assert_ne!(first.provider_path(), next.provider_path());
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn profile_observations_require_the_actual_checked_system_binding() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    assert_eq!(provider.readiness().profile, ProfileReadiness::Pending);
    provider
        .observe_profile(
            &provider_id(),
            ProfileReadiness::Collision {
                reason: "OPP UUID is already registered".into(),
            },
        )
        .unwrap();
    assert!(matches!(
        provider.readiness().profile,
        ProfileReadiness::Collision { .. }
    ));
    assert!(provider
        .observe_profile(
            &provider_id(),
            ProfileReadiness::Registered {
                bluez: ServiceBinding {
                    bus_id: "a".repeat(32),
                    owner: offer().transfer.device.bluez.unique_owner
                },
            },
        )
        .is_err());
    assert!(provider
        .readiness()
        .missing_evidence
        .contains(&EvidenceGap::AbruptHelperDeathFence));
    assert!(provider
        .readiness()
        .missing_evidence
        .contains(&EvidenceGap::ProviderTimeoutGuard));

    let wrong = ProviderId {
        bus_epoch: 8,
        ..provider_id()
    };
    assert!(provider
        .observe_profile(&wrong, ProfileReadiness::Pending)
        .is_err());
    assert!(provider.observe_owner(wrong).is_err());
    assert!(provider.readiness().provider.is_none());
    assert!(provider.stage(&offer(), &destination()).is_err());
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn close_needs_reap_evidence_and_retains_ambiguous_bytes_without_publishing() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"partial");
    assert!(provider.close_stage(&stage).is_err());
    assert_eq!(read_file(stage.file.try_clone().unwrap()), b"partial");

    // Fake observation, without a process: closure is independent of a stock
    // terminal status and is still explicitly unconfirmed completeness.
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    provider.observe_owner_lost(&provider_id());
    let closed = provider.close_stage(&stage).unwrap();
    assert_eq!(closed.bytes, 7);
    assert_eq!(closed.identity(), stage.identity());
    assert_eq!(closed.offer(), &offer());
    assert!(!closed.completeness.reason.is_empty());
    assert_eq!(read_file(closed.held_file().unwrap()), b"partial");
    provider.shutdown().unwrap();
    assert!(provider.runtime().spec.remove_empty().is_err());
    drop(closed);
    drop(provider);
    owned_work::finish_retirements_for_test();
    assert_eq!(fs::read(stage.provider_path()).unwrap(), b"partial");
}

#[test]
fn held_stage_survives_path_replacement_and_discard_never_unlinks_the_replacement() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"original bytes");
    fs::remove_file(stage.provider_path()).unwrap();
    seeddesk_atomic_file::write(stage.provider_path(), b"another file").unwrap();
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let mut closed = provider.close_stage(&stage).unwrap();
    assert_eq!(read_file(closed.held_file().unwrap()), b"original bytes");
    assert!(closed.discard().is_err());
    assert_eq!(fs::read(stage.provider_path()).unwrap(), b"another file");
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn explicit_discard_removes_only_the_closed_attempt_and_empty_scaffold_can_be_removed() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"discard this");
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let mut closed = provider.close_stage(&stage).unwrap();
    let path = closed.recovery_path().to_owned();
    closed.discard().unwrap();
    closed.discard().unwrap();
    assert!(!path.exists());
    provider.shutdown().unwrap();
    let scope = provider.runtime().spec.path.clone();
    provider.runtime().spec.remove_empty().unwrap();
    assert!(!scope.exists());
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn partial_discard_can_retry_empty_directory_cleanup_without_requiring_the_old_payload() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"discard this");
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let mut closed = provider.close_stage(&stage).unwrap();
    let obstruction = stage.path.parent().unwrap().join("preserve-this");
    seeddesk_atomic_file::write(&obstruction, b"foreign entry").unwrap();
    assert!(closed.discard().is_err());
    assert!(!closed.payload_present);
    assert!(closed.directory_present);
    assert_eq!(fs::read(&obstruction).unwrap(), b"foreign entry");
    fs::remove_file(obstruction).unwrap();
    closed.discard().unwrap();
    assert!(!closed.directory_present);
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn discard_keeps_moved_held_objects_until_positive_retirement() {
    for directory in [false, true] {
        let mut fixture = Fixture::new();
        let (mut provider, mut closed) = closed_retention_fixture(&mut fixture);
        let original_fd = closed.payload().as_raw_fd();
        let directory_fd = closed.stage.directory.as_raw_fd();
        let mut moved = false;
        let result = closed.discard_with_unlink(
            ClosedStage::cleanup_retention_reservation,
            |parent, name, flags| {
                if flags.contains(AtFlags::REMOVEDIR) == directory {
                    // Controlled namespace change after the ordinary precheck.
                    // No claim is made that an adversarial replacement cannot
                    // be unlinked; the same original object must not be lost.
                    rustix::fs::renameat(parent, name, parent, "moved-original")?;
                    if directory {
                        mkdirat(parent, name, Mode::from_raw_mode(0o700))?;
                    } else {
                        let replacement = openat(
                            parent,
                            name,
                            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                            Mode::from_raw_mode(0o600),
                        )?;
                        drop(replacement);
                    }
                    moved = true;
                }
                Ok(unlinkat(parent, name, flags)?)
            },
        );
        assert!(moved && result.is_err());
        assert_eq!(closed.payload().as_raw_fd(), original_fd);
        assert_eq!(closed.stage.directory.as_raw_fd(), directory_fd);
        assert!(closed.directory_present);
        assert_eq!(closed.payload_present, !directory);
        assert!(!closed.disposition_durable);
        if directory {
            assert_ne!(closed.stage.directory.metadata().unwrap().nlink(), 0);
            rustix::fs::renameat(
                &closed.stage.parent,
                "moved-original",
                &closed.stage.parent,
                closed.stage.name.as_str(),
            )
            .unwrap();
        } else {
            assert_eq!(read_file(closed.held_file().unwrap()), b"received bytes");
            assert_eq!(closed.payload().metadata().unwrap().nlink(), 1);
            rustix::fs::renameat(
                &closed.stage.directory,
                "moved-original",
                &closed.stage.directory,
                PAYLOAD,
            )
            .unwrap();
        }
        closed.discard().unwrap();
        assert_eq!(closed.payload().metadata().unwrap().nlink(), 0);
        assert_eq!(closed.stage.directory.metadata().unwrap().nlink(), 0);
        assert!(closed.disposition_durable);
        closed.discard().unwrap();
        provider.settle().unwrap();
    }
}

#[test]
fn missing_payload_requires_held_inode_retirement_before_discard() {
    let mut fixture = Fixture::new();
    let (mut provider, mut closed) = closed_retention_fixture(&mut fixture);
    let path = closed.recovery_path().to_path_buf();
    let alias = path.parent().unwrap().join("held-alias");
    fs::hard_link(&path, &alias).unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(closed.payload().metadata().unwrap().nlink(), 1);
    assert!(closed.discard().is_err());
    assert!(closed.payload_present && closed.directory_present);
    assert!(!closed.disposition_durable);
    assert_eq!(read_file(closed.held_file().unwrap()), b"received bytes");
    fs::remove_file(alias).unwrap();
    closed.discard().unwrap();
    assert_eq!(closed.payload().metadata().unwrap().nlink(), 0);
    assert_eq!(closed.stage.directory.metadata().unwrap().nlink(), 0);
    provider.settle().unwrap();
}

#[test]
fn already_missing_payload_and_directory_require_both_held_retirement_receipts() {
    let mut fixture = Fixture::new();
    let (mut provider, mut closed) = closed_retention_fixture(&mut fixture);
    let path = closed.recovery_path().to_path_buf();
    fs::remove_file(&path).unwrap();
    fs::remove_dir(path.parent().unwrap()).unwrap();
    assert_eq!(closed.payload().metadata().unwrap().nlink(), 0);
    assert_eq!(closed.stage.directory.metadata().unwrap().nlink(), 0);
    closed.discard().unwrap();
    assert!(!closed.payload_present && !closed.directory_present);
    assert!(closed.disposition_durable);
    provider.settle().unwrap();
}

#[test]
fn publication_receipt_keeps_unconfirmed_outcome_and_cleans_only_empty_source_stage() {
    let mut fixture = Fixture::new();
    let destination_path = fixture._directory.join("chosen");
    fs::create_dir(&destination_path).unwrap();
    let directory = absolute_directory(&destination_path).unwrap();
    fchmod(&directory, Mode::from_raw_mode(0o700)).unwrap();
    let publisher = seeddesk_atomic_file::PublishDirectory::from_file(directory).unwrap();
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"unconfirmed received data");
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let mut closed = provider.close_stage(&stage).unwrap();
    let published = publisher
        .publish_held(
            closed.source_directory(),
            closed.source_name(),
            closed.payload(),
            "saved.txt",
        )
        .unwrap();
    let mut wrong = published.clone();
    wrong.file.inode = wrong.file.inode.wrapping_add(1);
    assert!(closed.accept_publication(&wrong).is_err());
    closed.accept_publication(&published).unwrap();
    assert!(!closed.completeness.reason.is_empty());
    assert_eq!(published.file.inode, stage.identity().inode);
    // A later move of the published entry cannot revoke the committed receipt.
    fs::rename(
        destination_path.join("saved.txt"),
        destination_path.join("moved.txt"),
    )
    .unwrap();
    closed.accept_publication(&published).unwrap();
    closed.discard().unwrap();
    closed.discard().unwrap();
    assert_eq!(
        fs::read(destination_path.join("moved.txt")).unwrap(),
        b"unconfirmed received data"
    );
    assert!(!stage.path.parent().unwrap().exists());
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn privileged_or_mixed_credentials_do_not_establish_the_guard_contract() {
    let without_capabilities = "CapEff:\t0\nCapPrm:\t0\nCapInh:\t0\nCapAmb:\t0\n";
    assert_eq!(
        unprivileged_account(&format!(
            "Uid:\t1000 1000 1000 1000\n{without_capabilities}"
        ))
        .unwrap(),
        1000
    );
    for status in [
        "Uid:\t0 0 0 0\nCapEff:\t0\n",
        "Uid:\t1000 1001 1000 1000\nCapEff:\t0\n",
        "Uid:\t1000 1000 1000 1000\nCapEff:\t2\n",
        "Uid:\t1000 1000 1000 1000\n",
    ] {
        assert!(unprivileged_account(status).is_err());
    }
    for field in ["CapEff", "CapPrm", "CapInh", "CapAmb"] {
        let status = format!(
            "Uid:\t1000 1000 1000 1000\n{}",
            without_capabilities.replace(&format!("{field}:\t0"), &format!("{field}:\t2"))
        );
        assert!(unprivileged_account(&status).is_err());
    }
    assert_eq!(
        bus_address(Path::new("/private/a,b %/socket")),
        "unix:path=/private/a%2cb%20%25/socket"
    );
}

#[test]
fn trusted_route_refuses_before_checked_admission_or_after_settlement() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    assert!(provider.trusted_route().is_err());
    assert!(provider.connect().is_err());
    assert!(provider.runtime().daemon.is_none());
    assert!(provider.runtime().bus.is_none());
    assert_eq!(provider.provider_id().unwrap(), provider_id());
    provider.settle().unwrap();
    assert!(provider.settlement().scaffold_removed);
    assert_eq!(
        provider.settlement().profile_release,
        ProfileRelease::Unproven
    );
    assert!(provider.observe_owner(provider_id()).is_err());
    assert!(provider.stage(&offer(), &destination()).is_err());
    assert!(
        provider.start_bus().is_err(),
        "an ended lease must refuse before spawn"
    );
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn copied_route_guard_is_invalidated_by_retirement_without_starting_a_process() {
    let mut fixture = Fixture::new();
    let provider = fixture.provider();
    // Only a fixture inside this private module can construct an unverified
    // route; the production factory above refuses to mint it.
    let route = OwnedRoute {
        guard: Arc::clone(&provider.runtime().route_guard),
        socket: provider.runtime().spec.socket.clone(),
        provider: provider_id(),
        bus_id: "0123456789abcdef0123456789abcdef".into(),
    };
    assert!(route.socket().is_ok());
    assert_eq!(route.provider(), &provider_id());
    assert_eq!(
        route.launch(),
        RequestId {
            owner: 71,
            serial: 1
        }
    );
    drop(provider);
    assert!(
        route.socket().is_err(),
        "invalidation precedes async retirement"
    );
    owned_work::finish_retirements_for_test();
}

#[test]
fn settle_finishes_empty_scaffold_cleanup_and_retries_after_partial_removal() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let scope = provider.runtime().spec.path.clone();
    let socket = provider.runtime().spec.socket.clone();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    drop(listener); // Controlled socket closure, with no provider process.
    let obstruction = scope.join("bus/keep.txt");
    seeddesk_atomic_file::write(&obstruction, b"preserve unexpected entry").unwrap();
    assert!(provider.settle().is_err());
    assert!(
        !scope.join(ROOT).exists(),
        "the first cleanup already removed the empty root"
    );
    assert!(!socket.exists(), "the exact closed socket was retired");
    assert!(!provider.settlement().scaffold_removed);
    assert_eq!(
        fs::read(&obstruction).unwrap(),
        b"preserve unexpected entry"
    );
    fs::remove_file(obstruction).unwrap();
    provider.settle().unwrap();
    provider.settle().unwrap();
    assert!(!scope.exists());
    assert!(provider.settlement().scaffold_removed);
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn fixed_directory_preparation_refuses_symlink_components_and_existing_public_leaf() {
    let fixture = Fixture::new();
    let uid = fixture.spec().root.uid;
    let base = fixture._directory.join("state");
    fs::create_dir(&base).unwrap();
    fchmod(
        absolute_directory(&base).unwrap(),
        Mode::from_raw_mode(0o700),
    )
    .unwrap();
    let private = base.join("settings/obex");
    // The runner deliberately leaves host root unmapped. Exercise the same
    // production walk from this actual private root, without trusting that UID.
    let prepare = |relative: &str| {
        prepare_fixed_directory_below(absolute_directory(&base).unwrap(), Path::new(relative), uid)
    };
    let first = prepare("settings/obex").unwrap();
    let second = prepare("settings/obex").unwrap();
    assert_eq!(
        FileIdentity::of(&first.metadata().unwrap()),
        FileIdentity::of(&second.metadata().unwrap()),
    );
    assert_eq!(
        FileIdentity::of(&first.metadata().unwrap()),
        FileIdentity::of(&absolute_directory(&private).unwrap().metadata().unwrap()),
    );
    assert!(prepare_fixed_directory(Path::new("settings/obex"), uid).is_err());
    let root_uid = absolute_directory(Path::new("/"))
        .unwrap()
        .metadata()
        .unwrap()
        .uid();
    if root_uid == 0 || root_uid == uid {
        let absolute = prepare_fixed_directory(&private, uid).unwrap();
        assert_eq!(
            FileIdentity::of(&absolute.metadata().unwrap()),
            FileIdentity::of(&first.metadata().unwrap()),
        );
    } else {
        assert_eq!(
            prepare_fixed_directory(&private, uid).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied,
        );
    }
    assert_eq!(fs::metadata(&private).unwrap().mode() & 0o7777, 0o700);
    let link = base.join("link");
    symlink(&private, &link).unwrap();
    assert!(prepare("link/other").is_err());
    assert!(!private.join("other").exists());
    fchmod(
        absolute_directory(&base).unwrap(),
        Mode::from_raw_mode(0o777),
    )
    .unwrap();
    assert!(prepare("settings/obex").is_err());
    fchmod(
        absolute_directory(&base).unwrap(),
        Mode::from_raw_mode(0o700),
    )
    .unwrap();
    fchmod(
        absolute_directory(&private).unwrap(),
        Mode::from_raw_mode(0o755),
    )
    .unwrap();
    assert!(prepare("settings/obex").is_err());
}

#[test]
fn diagnostic_agent_rejects_every_push_even_during_registration_and_never_returns_a_filename() {
    use dbus::CallHandler;
    let mut handler = RejectAll {
        owner: provider_id().unique_owner,
        released: false,
    };
    let call = dbus::Message::call(
        "",
        "/org/seeddesk/Settings/ObexCostAgent",
        "org.bluez.obex.Agent1",
        "AuthorizePush",
        vec![dbus::Value::ObjectPath("/any/transfer".into())],
    );
    let reply = handler.handle(&call).unwrap();
    assert_eq!(
        reply.error_name.as_deref(),
        Some("org.bluez.obex.Error.Rejected")
    );
    assert_eq!(reply.kind, dbus::MESSAGE_TYPE_ERROR);
}

#[test]
fn provider_removed_payload_can_be_discarded_without_unlinking_a_foreign_replacement() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"retained bytes");
    fs::remove_file(stage.provider_path()).unwrap();
    assert_eq!(stage.file.metadata().unwrap().nlink(), 0);
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let mut closed = provider.close_stage(&stage).unwrap();
    closed.discard().unwrap();
    closed.discard().unwrap();
    assert_eq!(read_file(closed.held_file().unwrap()), b"retained bytes");
    drop(provider);
    owned_work::finish_retirements_for_test();

    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"original");
    fs::remove_file(stage.provider_path()).unwrap();
    seeddesk_atomic_file::write(stage.provider_path(), b"replacement").unwrap();
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let mut closed = provider.close_stage(&stage).unwrap();
    assert!(closed.discard().is_err());
    assert_eq!(fs::read(stage.provider_path()).unwrap(), b"replacement");
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn profile_change_notifications_cover_callback_failure_and_end_without_polling() {
    let observation = Mutex::new(ProfileLog::default());
    let changed = wait::Signal::new();
    let wake = changed.subscribe().unwrap();
    wake.clear().unwrap();
    assert_eq!(observation.lock().unwrap().state, ProfileLogState::Pending);
    assert!(!wait::ready(&*wake, wait::Interest::Readable, &wait::Now).unwrap());
    // The actual callback is published between the predicate look and wait.
    record_profile_change(&observation, &changed, |log| {
        observe_profile_line(log, b"obexd[123]: obexd/plugins/bluetooth.c:register_profile_reply() Profile /org/bluez/obex/00001105_0000_1000_8000_00805f9b34fb registered", 123);
    });
    assert!(wait::ready(&*wake, wait::Interest::Readable, &wait::Now).unwrap());
    wake.clear().unwrap();
    assert_eq!(
        observation.lock().unwrap().state,
        ProfileLogState::RegisteredCandidate
    );
    assert!(!wait::ready(&*wake, wait::Interest::Readable, &wait::Now).unwrap());
    // Coalesced read-failure and EOF notifications preserve the final state.
    record_profile_change(&observation, &changed, |log| {
        log.state = ProfileLogState::Failed
    });
    record_profile_change(&observation, &changed, |log| log.ended = true);
    assert!(wait::ready(&*wake, wait::Interest::Readable, &wait::Now).unwrap());
    wake.clear().unwrap();
    let log = observation.lock().unwrap();
    assert_eq!(log.state, ProfileLogState::Failed);
    assert!(log.ended);
}

#[test]
fn launch_cancel_notification_cannot_be_lost_between_check_and_wait() {
    let job = prepare_exchange(
        RequestId {
            owner: 71,
            serial: 9,
        },
        selected_binding(),
    )
    .unwrap();
    let wake = job.cancellation.subscribe().unwrap();
    wake.clear().unwrap();
    assert!(!job.cancelled.load(Ordering::Acquire));
    job.cancel();
    assert!(wait::ready(&*wake, wait::Interest::Readable, &wait::Now).unwrap());
    // Clearing BEFORE rechecking does not erase the persistent predicate.
    wake.clear().unwrap();
    assert!(job.cancelled.load(Ordering::Acquire));
    assert!(!wait::ready(&*wake, wait::Interest::Readable, &wait::Now).unwrap());
    assert!(job.run().is_err());
    assert!(matches!(
        job.take().unwrap(),
        LaunchOutcome::Failed { owner: None, .. }
    ));
}

#[test]
fn profile_log_requires_exact_owned_pid_and_opp_receipt_and_latches_loss_or_failure() {
    let success = b"obexd[123]: obexd/plugins/bluetooth.c:register_profile_reply() Profile /org/bluez/obex/00001105_0000_1000_8000_00805f9b34fb registered";
    let mut log = ProfileLog::default();
    observe_profile_line(&mut log, success, 999);
    assert_eq!(log.state, ProfileLogState::Pending);
    observe_profile_line(&mut log, success, 123);
    assert_eq!(log.state, ProfileLogState::RegisteredCandidate);
    observe_profile_line(
        &mut log,
        b"obexd[123]: obexd/plugins/bluetooth.c:name_released() org.bluez disappered",
        123,
    );
    observe_profile_line(&mut log, success, 123);
    assert_eq!(log.state, ProfileLogState::Lost);
    let mut log = ProfileLog::default();
    observe_profile_line(&mut log, b"obexd[123]: bluetooth: RequestProfile error: org.bluez.Error.NotPermitted, UUID already registered", 123);
    observe_profile_line(&mut log, success, 123);
    assert_eq!(log.state, ProfileLogState::Collision);
}

#[test]
fn prepared_stage_binds_whole_destination_before_any_filename_can_be_granted() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let preparation = provider.prepare_stage(&offer(), &destination()).unwrap();
    assert_eq!(preparation.status(), PreparationStatus::Pending);
    assert!(provider
        .take_prepared(&offer(), &destination(), &preparation)
        .is_err());
    preparation.run().unwrap();
    assert_eq!(preparation.status(), PreparationStatus::Ready);
    let mut other = destination();
    other.name = "changed.txt".into();
    assert!(provider
        .take_prepared(&offer(), &other, &preparation)
        .is_err());
    other = destination();
    other.directory.lease += 1;
    assert!(provider
        .take_prepared(&offer(), &other, &preparation)
        .is_err());
    let stage = provider
        .take_prepared(&offer(), &destination(), &preparation)
        .unwrap();
    assert_eq!(preparation.status(), PreparationStatus::Taken);
    assert!(provider.authorize_stage(&stage, &destination()).is_ok());
    assert!(provider.authorize_stage(&stage, &other).is_err());
    assert!(provider
        .take_prepared(&offer(), &destination(), &preparation)
        .is_err());
    assert_eq!(stage.held_metadata().unwrap().len(), 0);
    // This stage was taken by the Agent boundary, so job cleanup cannot erase
    // it. The fixture deliberately supplies no terminal/reap close witness.
    preparation.cleanup_unadmitted().unwrap();
    assert!(stage.provider_path().is_file());
    provider.shutdown().unwrap();
    assert!(provider
        .terminal_observation(offer().transfer.request)
        .is_err());
    drop(provider);
    owned_work::finish_retirements_for_test();
}

#[test]
fn stale_ungranted_preparation_cleanup_is_retryable_and_blocks_no_native_receipt() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let preparation = provider.prepare_stage(&offer(), &destination()).unwrap();
    assert!(provider.settle().is_ok());
    assert_eq!(preparation.status(), PreparationStatus::Cleaned);
    assert!(preparation.run().is_err());
    preparation.cleanup_unadmitted().unwrap();
    assert!(matches!(
        provider
            .terminal_observation(provider.diagnostic_identity().launch)
            .unwrap()
            .profile,
        ProfileFinalization::NotAcquired
    ));
    provider.settle().unwrap();
}

#[test]
fn late_ready_preparation_keeps_its_stage_until_explicit_unadmitted_cleanup() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let preparation = provider.prepare_stage(&offer(), &destination()).unwrap();
    preparation.run().unwrap();
    let path = preparation
        .0
        .lock()
        .unwrap()
        .stage
        .as_ref()
        .unwrap()
        .provider_path()
        .to_path_buf();
    provider.shutdown().unwrap();
    assert!(provider
        .take_prepared(&offer(), &destination(), &preparation)
        .is_err());
    assert!(path.is_file());
    preparation.cleanup_unadmitted().unwrap();
    preparation.cleanup_unadmitted().unwrap();
    assert!(!path.exists());
    provider.settle().unwrap();
    assert!(provider.settlement().scaffold_removed);
}

#[test]
fn retained_stop_and_storage_results_block_finalization_until_actor_acceptance() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let actor = provider.diagnostic_identity().launch;
    let stop = provider.prepare_shutdown();
    assert_eq!(stop.status(), NativeWorkStatus::Pending);
    assert!(provider.accept_shutdown(&stop).is_err());
    assert!(provider
        .prepare_finalization(FinalizationMode::Empty)
        .is_err());
    stop.run().unwrap();
    assert_eq!(stop.status(), NativeWorkStatus::Ready);
    assert_eq!(provider.runtime().native_pending.load(Ordering::Acquire), 1);
    assert!(
        provider.settle().is_err(),
        "worker completion cannot impersonate actor acceptance"
    );
    let reaped = provider.accept_shutdown(&stop).unwrap();
    provider.validate_reaped(&reaped).unwrap();
    provider.accept_shutdown(&stop).unwrap();
    assert_eq!(provider.runtime().native_pending.load(Ordering::Acquire), 0);
    let finalization = provider
        .prepare_finalization(FinalizationMode::Empty)
        .unwrap();
    assert!(provider.accept_finalization(&finalization).is_err());
    let scope = provider.runtime().spec.path.clone();
    finalization.run().unwrap();
    assert!(!scope.exists());
    assert_eq!(finalization.status(), NativeWorkStatus::Ready);
    assert!(provider.terminal_observation(actor).is_err());
    assert!(provider.settle().is_err());
    assert!(provider
        .accept_finalization(&finalization)
        .unwrap()
        .is_none());
    assert!(matches!(
        provider.terminal_observation(actor).unwrap().profile,
        ProfileFinalization::NotAcquired
    ));
    assert_eq!(provider.runtime().native_pending.load(Ordering::Acquire), 0);
    assert!(provider
        .prepare_finalization(FinalizationMode::Keep)
        .is_err());
    finalization.run().unwrap();
    provider.accept_finalization(&finalization).unwrap();
}

#[test]
fn close_job_holds_original_descriptor_and_stage_key_until_exact_actor_receipt() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"received bytes");
    let original_fd = stage.file.as_raw_fd();
    // Controlled native observation, not an executed provider or reap.
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let stop = provider.prepare_shutdown();
    stop.run().unwrap();
    let reaped = provider.accept_shutdown(&stop).unwrap();
    let close = provider
        .prepare_reaped_close(Box::new(stage), &reaped)
        .unwrap_or_else(|(_, reason)| panic!("{reason}"));
    assert_eq!(close.status(), NativeWorkStatus::Pending);
    assert!(provider.accept_closed(&close).is_err());
    assert!(provider
        .prepare_finalization(FinalizationMode::Empty)
        .is_err());
    close.run().unwrap();
    assert_eq!(close.status(), NativeWorkStatus::Ready);
    assert_eq!(provider.runtime().native_pending.load(Ordering::Acquire), 1);
    assert!(provider
        .runtime()
        .staged
        .borrow()
        .contains(&(offer().transfer, 19)));
    let mut other_fixture = Fixture::new();
    let other = other_fixture.provider();
    assert!(other.accept_closed(&close).is_err());
    assert_eq!(close.status(), NativeWorkStatus::Ready);
    let mut closed = provider.accept_closed(&close).unwrap();
    assert_eq!(
        closed.payload().as_raw_fd(),
        original_fd,
        "closure adopts rather than clones the held file"
    );
    assert_eq!(closed.bytes, 14);
    assert_eq!(provider.runtime().native_pending.load(Ordering::Acquire), 0);
    assert!(provider.runtime().staged.borrow().is_empty());
    assert!(provider.accept_closed(&close).is_err());
    closed.discard().unwrap();
    provider.settle().unwrap();
    drop(other);
    owned_work::finish_retirements_for_test();
}

#[test]
fn failed_or_panicked_close_work_retains_actual_stage_for_retry() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let mut stage = provider.stage(&offer(), &destination()).unwrap();
    receive_bytes(&stage, b"retry data");
    let actual = stage.identity;
    stage.identity.inode = stage.identity.inode.wrapping_add(1);
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let stop = provider.prepare_shutdown();
    stop.run().unwrap();
    let reaped = provider.accept_shutdown(&stop).unwrap();
    let close = provider
        .prepare_reaped_close(Box::new(stage), &reaped)
        .unwrap_or_else(|(_, reason)| panic!("{reason}"));
    assert!(close.run().is_err());
    assert!(matches!(close.status(), NativeWorkStatus::Failed { .. }));
    {
        let mut job = close.0.lock().unwrap();
        assert_eq!(
            job.stage.as_ref().unwrap().file.metadata().unwrap().len(),
            10
        );
        job.stage.as_mut().unwrap().identity = actual;
        assert_eq!(close.status(), NativeWorkStatus::Working);
        assert!(provider.accept_closed(&close).is_err());
    }
    let poisoned = close.clone();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let mut job = poisoned.0.lock().unwrap();
            job.status = NativeWorkStatus::Working;
            panic!("controlled close worker failure before taking the stage");
        }))
        .is_err()
    );
    assert!(matches!(close.status(), NativeWorkStatus::Failed { .. }));
    assert_eq!(provider.runtime().native_pending.load(Ordering::Acquire), 1);
    close.run().unwrap();
    assert_eq!(close.status(), NativeWorkStatus::Ready);
    let mut closed = provider.accept_closed(&close).unwrap();
    assert_eq!(closed.identity(), actual);
    assert_eq!(closed.bytes, 10);
    closed.discard().unwrap();
    provider.settle().unwrap();
}

#[test]
fn a_stop_receipt_from_another_scope_never_closes_this_stages_writer() {
    let mut fixture = Fixture::new();
    let provider = fixture.provider();
    let stage = provider.stage(&offer(), &destination()).unwrap();
    let mut other_fixture = Fixture::new();
    let mut other = other_fixture.provider();
    let stop = other.prepare_shutdown();
    stop.run().unwrap();
    let receipt = other.accept_shutdown(&stop).unwrap();
    let (stage, _) = provider
        .prepare_reaped_close(Box::new(stage), &receipt)
        .err()
        .expect("different ownership must refuse");
    assert!(stage.provider_path().is_file());
    assert_eq!(provider.runtime().native_pending.load(Ordering::Acquire), 0);
    assert!(provider
        .runtime()
        .staged
        .borrow()
        .contains(&(offer().transfer, 19)));
    drop(stage);
    drop(provider);
    drop(other);
    owned_work::finish_retirements_for_test();
}

#[test]
fn exact_reap_closes_unconsumed_approved_preparation_without_losing_zero_or_partial_data() {
    for bytes in [b"".as_slice(), b"reserved bytes".as_slice()] {
        let mut fixture = Fixture::new();
        let mut provider = fixture.provider();
        let preparation = provider.prepare_stage(&offer(), &destination()).unwrap();
        preparation.run().unwrap();
        let original_fd = {
            let job = preparation.0.lock().unwrap();
            let stage = job.stage.as_ref().unwrap();
            receive_bytes(stage, bytes);
            stage.file.as_raw_fd()
        };
        // This fixture supplies an explicit cached child observation. It
        // executes no provider and makes no native runtime-proof claim.
        provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
        let stop = provider.prepare_shutdown();
        stop.run().unwrap();
        let reaped = provider.accept_shutdown(&stop).unwrap();
        let mut wrong_destination = destination();
        wrong_destination.name = "other.txt".into();
        assert!(provider
            .prepare_reaped_preparation(&offer(), &wrong_destination, &preparation, &reaped)
            .is_err());
        assert_eq!(preparation.status(), PreparationStatus::Ready);
        assert!(provider.runtime().staged.borrow().is_empty());
        let close = provider
            .prepare_reaped_preparation(&offer(), &destination(), &preparation, &reaped)
            .unwrap();
        assert_eq!(preparation.status(), PreparationStatus::Taken);
        assert!(provider
            .prepare_finalization(FinalizationMode::Empty)
            .is_err());
        close.run().unwrap();
        let mut closed = provider.accept_closed(&close).unwrap();
        assert_eq!(closed.payload().as_raw_fd(), original_fd);
        assert_eq!(closed.bytes, bytes.len() as u64);
        assert_eq!(read_file(closed.held_file().unwrap()), bytes);
        assert!(matches!(
            closed.closure,
            ClosureEvidence::ProviderReaped { .. }
        ));
        assert!(!closed.completeness.reason.is_empty());
        assert!(
            closed.recovery_path().exists(),
            "only explicit disposition removes data"
        );
        closed.discard().unwrap();
        provider.settle().unwrap();
    }
}

#[test]
fn a_foreign_reap_never_consumes_the_original_ready_preparation() {
    let mut fixture = Fixture::new();
    let provider = fixture.provider();
    let preparation = provider.prepare_stage(&offer(), &destination()).unwrap();
    preparation.run().unwrap();
    let mut other_fixture = Fixture::new();
    let mut other = other_fixture.provider();
    other.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let stop = other.prepare_shutdown();
    stop.run().unwrap();
    let reaped = other.accept_shutdown(&stop).unwrap();
    assert!(provider
        .prepare_reaped_preparation(&offer(), &destination(), &preparation, &reaped)
        .is_err());
    assert_eq!(preparation.status(), PreparationStatus::Ready);
    assert!(preparation.0.lock().unwrap().stage.is_some());
    assert!(provider.runtime().staged.borrow().is_empty());
    preparation.cleanup_unadmitted().unwrap();
    drop(provider);
    drop(other);
    owned_work::finish_retirements_for_test();
}

#[test]
fn unknown_retained_failures_block_cleanup_in_preparation_and_runtime() {
    let mut fixture = Fixture::new();
    let mut provider = fixture.provider();
    let preparation = provider.prepare_stage(&offer(), &destination()).unwrap();
    preparation
        .0
        .lock()
        .unwrap()
        .retained
        .borrow_mut()
        .failures
        .push(io::Error::other("controlled unknown retained failure"));
    assert!(preparation.cleanup_unadmitted().is_err());
    assert!(matches!(
        preparation.status(),
        PreparationStatus::Failed { .. }
    ));
    {
        let mut job = preparation.0.lock().unwrap();
        assert!(job.root.is_some());
        assert_eq!(job.retained.borrow().failures.len(), 1);
        // Only controlled fixture repair removes the unknown observation.
        job.retained.borrow_mut().failures.clear();
        job.status = PreparationStatus::Working;
    }
    let poisoned = preparation.clone();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _job = poisoned.0.lock().unwrap();
            panic!("controlled preparation cleanup interruption");
        }))
        .is_err()
    );
    preparation.cleanup_unadmitted().unwrap();
    assert_eq!(preparation.status(), PreparationStatus::Cleaned);
    let scope = provider.runtime().spec.path.clone();
    provider
        .runtime()
        .unadmitted
        .borrow_mut()
        .failures
        .push(io::Error::other("controlled unknown runtime failure"));
    assert!(provider.settle().is_err());
    assert!(
        scope.exists(),
        "no scaffold removal can precede exact cleanup"
    );
    assert!(!provider.settlement().scaffold_removed);
    assert_eq!(provider.runtime().unadmitted.borrow().failures.len(), 1);
    provider.runtime().unadmitted.borrow_mut().failures.clear();
    provider.settle().unwrap();
    assert!(!scope.exists());
}
