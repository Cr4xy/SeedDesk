use super::*;
use std::os::unix::fs::{FileTypeExt, MetadataExt};

fn places(root: &Path, machine: bool) -> Places {
    let launches = root.join("launches");
    let x11 = root.join("view-x11");
    fs::create_dir(&launches).unwrap();
    fs::create_dir(&x11).unwrap();
    let machine = machine.then(|| {
        fs::create_dir(root.join("machine-tmp")).unwrap();
        fs::create_dir(root.join("machine-tmp/.X11-unix")).unwrap();
        MachineDirectories {
            temporary: File::open(root.join("machine-tmp")).unwrap().into(),
            x11: File::open(root.join("machine-tmp/.X11-unix"))
                .unwrap()
                .into(),
        }
    });
    Places {
        root: launches,
        x11,
        machine,
    }
}

#[test]
fn a_launch_runtime_is_private_with_an_empty_authority_and_linked_cooperation() {
    let directory = tempfile::tempdir().unwrap();
    let launches = Launches::new(places(directory.path(), false));
    let endpoints = vec!["app/org.example.Tool".to_owned()];
    let first = launches.prepare(&endpoints).unwrap();
    let second = launches.prepare(&endpoints).unwrap();
    assert_eq!(first, directory.path().join("launches/1"));
    assert_eq!(second, directory.path().join("launches/2"));
    let metadata = fs::metadata(&first).unwrap();
    assert_eq!(metadata.mode() & 0o7777, 0o700);
    let authority = fs::metadata(first.join(XAUTHORITY)).unwrap();
    assert_eq!((authority.len(), authority.mode() & 0o777), (0, 0o600));
    let shared = directory
        .path()
        .join("launches/cooperation/app/org.example.Tool");
    for runtime in [&first, &second] {
        let link = runtime.join("app/org.example.Tool");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), shared);
    }
    assert_eq!(fs::metadata(&shared).unwrap().mode() & 0o777, 0o700);
    assert!(launches.prepare(&["../escape".to_owned()]).is_err());
    assert!(!directory.path().join("launches/3").exists());
    launches.release(&first);
    assert!(!first.exists());
    assert!(shared.is_dir());
}

#[test]
fn an_earlier_brokers_directory_is_skipped_rather_than_adopted() {
    let directory = tempfile::tempdir().unwrap();
    let places = places(directory.path(), false);
    fs::create_dir(places.root.join("1")).unwrap();
    seeddesk_atomic_file::write(places.root.join("1/left-behind"), b"x").unwrap();
    let launches = Launches::new(places);
    let runtime = launches.prepare(&[]).unwrap();
    assert_eq!(runtime.file_name().unwrap(), "2");
    assert!(directory.path().join("launches/1/left-behind").exists());
}

#[test]
fn displays_are_reserved_machine_wide_and_released_by_identity() {
    let directory = tempfile::tempdir().unwrap();
    let launches = Launches::new(places(directory.path(), true));
    let runtime = launches.prepare(&[]).unwrap();
    // Another program already holds 64 through its lock; 65 has a live
    // foreign socket in the machine directory.
    let machine = directory.path().join("machine-tmp");
    seeddesk_atomic_file::write(machine.join(".X64-lock"), format!("{:>10}\n", 1)).unwrap();
    let _foreign = UnixListener::bind(machine.join(".X11-unix/X65")).unwrap();
    let (number, listeners) = launches.bind_x11(&runtime).unwrap();
    assert_eq!(number, 66);
    assert_eq!(listeners.len(), 2);
    let lock = fs::read_to_string(machine.join(".X66-lock")).unwrap();
    assert_eq!(lock, format!("{:>10}\n", std::process::id()));
    assert!(directory.path().join("view-x11/X66").exists());
    assert!(machine.join(".X11-unix/X66").exists());
    // The lock of 65 was given back when its alias was refused.
    assert!(!machine.join(".X65-lock").exists());
    let other = launches.prepare(&[]).unwrap();
    assert_eq!(launches.bind_x11(&other).unwrap().0, 67);
    launches.release(&runtime);
    for gone in [
        machine.join(".X66-lock"),
        machine.join(".X11-unix/X66"),
        directory.path().join("view-x11/X66"),
    ] {
        assert!(!gone.exists(), "{gone:?}");
    }
    assert!(machine.join(".X64-lock").exists());
    assert!(machine.join(".X11-unix/X65").exists());
    assert!(machine.join(".X67-lock").exists());
}

#[test]
fn a_lock_this_account_left_for_an_ended_process_is_reclaimed() {
    let directory = tempfile::tempdir().unwrap();
    let launches = Launches::new(places(directory.path(), true));
    let runtime = launches.prepare(&[]).unwrap();
    let machine = directory.path().join("machine-tmp");
    // No process has this number: PIDs never exceed the kernel's limit.
    seeddesk_atomic_file::write(machine.join(".X64-lock"), format!("{:>10}\n", u32::MAX)).unwrap();
    assert_eq!(launches.bind_x11(&runtime).unwrap().0, 64);
    assert_eq!(
        fs::read_to_string(machine.join(".X64-lock")).unwrap(),
        format!("{:>10}\n", std::process::id())
    );
}

#[test]
fn a_launch_keeps_its_x_server_in_the_session_when_every_machine_number_is_taken() {
    let directory = tempfile::tempdir().unwrap();
    let launches = Launches::new(places(directory.path(), true));
    let machine = directory.path().join("machine-tmp");
    // Another account planted every lock including one naming this process's PID; locks naming a
    // live process are never reclaimed, and releasing a session-only display must not remove that
    // foreign lock.
    for number in FIRST_DISPLAY..LAST_DISPLAY {
        let lock = machine.join(lock_name(number));
        match number {
            FIRST_DISPLAY => fs::create_dir(&lock).unwrap(),
            65 => std::os::unix::fs::symlink("/nowhere", &lock).unwrap(),
            _ => {
                seeddesk_atomic_file::write(&lock, format!("{:>10}\n", std::process::id())).unwrap()
            }
        }
    }
    let runtime = launches.prepare(&[]).unwrap();
    let (number, listeners) = launches.bind_x11(&runtime).unwrap();
    assert_eq!((number, listeners.len()), (FIRST_DISPLAY, 1));
    let view = directory.path().join(format!("view-x11/X{number}"));
    assert!(fs::symlink_metadata(&view).unwrap().file_type().is_socket());
    let _client = std::os::unix::net::UnixStream::connect(&view).unwrap();
    assert!(listeners[0].accept().is_ok());
    assert_eq!(fs::read_dir(machine.join(".X11-unix")).unwrap().count(), 0);
    let other = launches.prepare(&[]).unwrap();
    let (second, second_listeners) = launches.bind_x11(&other).unwrap();
    assert_eq!((second, second_listeners.len()), (65, 1));
    launches.release(&runtime);
    launches.release(&other);
    assert!(!view.exists());
    for number in FIRST_DISPLAY..LAST_DISPLAY {
        assert!(
            fs::symlink_metadata(machine.join(lock_name(number))).is_ok(),
            "{number}"
        );
    }
    // Once a number is free machine-wide again, launches reserve it there.
    fs::remove_file(machine.join(lock_name(100))).unwrap();
    let third = launches.prepare(&[]).unwrap();
    let (number, listeners) = launches.bind_x11(&third).unwrap();
    assert_eq!((number, listeners.len()), (100, 2));
    assert!(machine.join(".X11-unix/X100").exists());
}

#[test]
fn without_machine_directories_only_the_session_socket_is_bound() {
    let directory = tempfile::tempdir().unwrap();
    let launches = Launches::new(places(directory.path(), false));
    let runtime = launches.prepare(&[]).unwrap();
    let (number, listeners) = launches.bind_x11(&runtime).unwrap();
    assert_eq!((number, listeners.len()), (FIRST_DISPLAY, 1));
    let wayland = launches.bind_wayland(&runtime, "wayland-0").unwrap();
    drop(wayland);
    assert!(launches.bind_x11(Path::new("/not/a/launch")).is_err());
}

#[test]
fn destinations_belong_to_known_launches() {
    let directory = tempfile::tempdir().unwrap();
    let launches = Launches::new(places(directory.path(), false));
    let runtime = launches.prepare(&[]).unwrap();
    assert!(launches.destination(&runtime).is_err());
    launches
        .set_destination(&runtime, Path::new("/sys/fs/cgroup/x/cgroup.procs"))
        .unwrap();
    assert_eq!(
        launches.destination(&runtime).unwrap(),
        Path::new("/sys/fs/cgroup/x/cgroup.procs")
    );
    assert!(launches
        .set_destination(Path::new("/elsewhere"), Path::new("/x"))
        .is_err());
}

#[test]
fn every_declared_cooperation_socket_fits_below_the_longest_runtime_directory() {
    assert_eq!(
        MAX_RUNTIME_DIRECTORY_BYTES,
        "/run/seeddesk/launches/".len() + 16
    );
    assert!(fits_socket_address(
        "app/org.keepassxc.KeePassXC/org.keepassxc.KeePassXC.BrowserServer"
    ));
    assert!(fits_socket_address(
        "app/seeddesk-notepad/notepad-review-XXXXXX/item.sock"
    ));
    assert!(!fits_socket_address(&"x".repeat(68)));
}

#[test]
fn every_socket_a_launch_binds_is_its_owners_alone() {
    let directory = tempfile::tempdir().unwrap();
    let launches = Launches::new(places(directory.path(), true));
    let runtime = launches.prepare(&[]).unwrap();
    let wayland = launches.bind_wayland(&runtime, "wayland-0").unwrap();
    let (number, _listeners) = launches.bind_x11(&runtime).unwrap();
    for socket in [
        runtime.join("wayland-0"),
        directory.path().join(format!("view-x11/X{number}")),
        directory
            .path()
            .join(format!("machine-tmp/.X11-unix/X{number}")),
    ] {
        let metadata = fs::symlink_metadata(&socket).unwrap();
        assert!(metadata.file_type().is_socket(), "{socket:?}");
        assert_eq!(metadata.mode() & 0o777, 0o600, "{socket:?}");
    }
    let _client = std::os::unix::net::UnixStream::connect(runtime.join("wayland-0")).unwrap();
    assert!(wayland.accept().is_ok());
    // A path no Unix socket address holds is refused before anything is bound.
    let long = directory.path().join("x".repeat(120));
    assert!(bind_private(&long).is_err());
    assert!(!long.exists());
}
