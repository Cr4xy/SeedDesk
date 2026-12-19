use super::super::application_gpu_access::{gpu_bind_arguments, gpu_device_nodes};
use super::*;
use std::os::fd::AsFd;
use std::os::unix::fs::{symlink, PermissionsExt};

/// A machine of the test's own: a device root holding the named nodes as
/// plain files (presence is all the rule reads), a system root with a merged
/// `/usr`'s links, and an executable Bubblewrap stand-in.
struct Machine {
    _root: tempfile::TempDir,
    dev: PathBuf,
    system: PathBuf,
    bubblewrap: PathBuf,
    userns_exec: PathBuf,
}

impl Machine {
    fn with_devices(devices: &[&str]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let dev = root.path().join("dev");
        let system = root.path().join("system");
        fs::create_dir_all(&dev).unwrap();
        fs::create_dir_all(system.join("usr/lib")).unwrap();
        symlink("usr/lib", system.join("lib")).unwrap();
        fs::create_dir_all(system.join("sbin")).unwrap();
        for device in devices {
            let path = dev.join(device);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            if device.ends_with('/') {
                fs::create_dir_all(&path).unwrap();
            } else {
                seeddesk_atomic_file::write(&path, b"").unwrap();
            }
        }
        let bubblewrap = root.path().join("bwrap");
        seeddesk_atomic_file::write(&bubblewrap, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&bubblewrap, fs::Permissions::from_mode(0o755)).unwrap();
        let userns_exec = root.path().join("absent-userns-exec");
        Self {
            _root: root,
            dev,
            system,
            bubblewrap,
            userns_exec,
        }
    }

    fn host(&self) -> XServerSandboxHost<'_> {
        XServerSandboxHost {
            bubblewrap: &self.bubblewrap,
            userns_exec: &self.userns_exec,
            dev_root: &self.dev,
            system_root: &self.system,
        }
    }
}

fn account() -> fs::File {
    fs::File::open("/dev/null").unwrap()
}

fn strings(arguments: &[OsString]) -> Vec<String> {
    arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect()
}

fn pairs_after(arguments: &[String], flag: &str) -> Vec<(String, String)> {
    arguments
        .windows(3)
        .filter(|window| window[0] == flag)
        .map(|window| (window[1].clone(), window[2].clone()))
        .collect()
}

#[test]
fn the_x_server_opens_flatpaks_graphics_devices_except_the_display_nodes() {
    // This machine has the nodes an NVIDIA card beside an AMD one opens,
    // display/control nodes and malformed names that must not get device
    // access, and nodes no graphics driver uses.
    let machine = Machine::with_devices(&[
        "dri/",
        "dri/renderD128",
        "dri/renderD129",
        "dri/card0",
        "dri/card1",
        "dri/controlD64",
        "dri/renderD12x",
        "nvidia0",
        "nvidia1",
        "nvidiactl",
        "nvidia-modeset",
        "nvidia-uvm",
        "udmabuf",
        "kfd",
        "nvidia-caps/",
        "nvme0",
        "snd/",
        "input/",
        "hidraw0",
        "video0",
    ]);
    let nodes = gpu_device_nodes(&machine.dev);
    let destinations = nodes
        .iter()
        .map(|node| node.destination.display().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        destinations,
        [
            "/dev/dri/renderD128",
            "/dev/dri/renderD129",
            "/dev/udmabuf",
            "/dev/nvidiactl",
            "/dev/nvidia-modeset",
            "/dev/nvidia-uvm",
            "/dev/kfd",
            "/dev/nvidia0",
            "/dev/nvidia1",
        ],
        "the X server's devices must be Flatpak's graphics set except the display nodes"
    );
    for node in &nodes {
        let relative = node.destination.strip_prefix("/dev").unwrap();
        assert_eq!(node.source, machine.dev.join(relative));
    }
}

#[test]
fn gpu_bind_arguments_binds_dri_read_only_before_every_dev_bind() {
    let machine = Machine::with_devices(&[
        "dri/",
        "dri/renderD128",
        "dri/renderD129",
        "dri/card0",
        "dri/card1",
        "dri/controlD64",
        "dri/renderD12x",
        "nvidia0",
        "nvidia1",
        "nvidiactl",
        "nvidia-modeset",
        "nvidia-uvm",
        "udmabuf",
        "kfd",
        "nvidia-caps/",
        "nvme0",
        "snd/",
        "input/",
        "hidraw0",
        "video0",
    ]);
    let arguments = strings(&gpu_bind_arguments(&machine.dev));
    let bind_flags = [
        "--ro-bind",
        "--ro-bind-try",
        "--bind",
        "--bind-try",
        "--dev-bind",
        "--dev-bind-try",
    ];
    let dri_binds: Vec<(usize, &str, &str)> = arguments
        .windows(3)
        .enumerate()
        .filter(|(_, window)| bind_flags.contains(&window[0].as_str()) && window[2] == "/dev/dri")
        .map(|(index, window)| (index, window[0].as_str(), window[1].as_str()))
        .collect();
    assert_eq!(
        dri_binds.len(),
        1,
        "expected exactly one bind onto /dev/dri: {arguments:?}"
    );
    let (dri_index, dri_flag, dri_source) = dri_binds[0];
    assert_eq!(dri_flag, "--ro-bind");
    assert_eq!(dri_source, machine.dev.join("dri").display().to_string());

    let first_dev_bind = arguments
        .iter()
        .position(|arg| arg == "--dev-bind")
        .expect("machine has graphics device nodes");
    assert!(
        dri_index < first_dev_bind,
        "--ro-bind /dev/dri ({dri_index}) must stand before every --dev-bind ({first_dev_bind})"
    );
    for (_, destination) in pairs_after(&arguments, "--dev-bind") {
        assert_ne!(
            destination, "/dev/dri",
            "/dev/dri itself must never be bound with --dev-bind"
        );
        assert!(
            !destination.contains("card") && !destination.contains("controlD"),
            "display or control node bound with --dev-bind: {destination}"
        );
    }
}

#[test]
fn a_display_only_machine_gets_ro_dri_and_no_dri_dev_binds() {
    let machine = Machine::with_devices(&["dri/", "dri/card0"]);
    let arguments = strings(&gpu_bind_arguments(&machine.dev));
    let ro_binds = pairs_after(&arguments, "--ro-bind");
    assert_eq!(
        ro_binds,
        [(
            machine.dev.join("dri").display().to_string(),
            "/dev/dri".to_owned()
        )]
    );
    let dri_dev_binds: Vec<_> = pairs_after(&arguments, "--dev-bind")
        .into_iter()
        .filter(|(_, destination)| {
            destination == "/dev/dri" || destination.starts_with("/dev/dri/")
        })
        .collect();
    assert!(
        dri_dev_binds.is_empty(),
        "display-only machine must not --dev-bind anything below /dev/dri: {dri_dev_binds:?}"
    );
}

#[test]
fn a_machine_without_graphics_devices_gives_the_x_server_none() {
    let machine = Machine::with_devices(&["null", "snd/", "nvme0"]);
    assert_eq!(gpu_device_nodes(&machine.dev), []);
    let arguments = strings(
        &x_server_sandbox_arguments(Path::new("/opt/x/Xwayland"), &machine.host()).unwrap(),
    );
    assert!(
        pairs_after(&arguments, "--dev-bind").is_empty(),
        "a device was bound on a machine that has none: {arguments:?}"
    );
}

#[test]
fn the_x_server_sandbox_has_no_home_no_session_sockets_and_no_network() {
    let machine = Machine::with_devices(&["dri/", "dri/renderD128", "udmabuf"]);
    let server = Path::new("/home/person/.local/share/seeddesk/xserver/Xwayland");
    let arguments = strings(&x_server_sandbox_arguments(server, &machine.host()).unwrap());

    for flag in [
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-net",
        "--die-with-parent",
        "--new-session",
    ] {
        assert!(
            arguments.iter().any(|argument| argument == flag),
            "{flag} is missing: {arguments:?}"
        );
    }
    assert!(arguments
        .windows(2)
        .any(|pair| pair == ["--cap-drop", "ALL"]));

    let writable = pairs_after(&arguments, "--bind");
    assert!(
        writable.is_empty(),
        "the X server can write to a place outside its sandbox: {writable:?}"
    );
    for directory in ["/tmp", "/run"] {
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--tmpfs", directory]),
            "{directory} is not a private, empty directory: {arguments:?}"
        );
    }

    let mut read_only = pairs_after(&arguments, "--ro-bind")
        .into_iter()
        .chain(pairs_after(&arguments, "--ro-bind-try"))
        .collect::<Vec<_>>();
    let dri_ro: Vec<_> = read_only
        .iter()
        .filter(|(_, destination)| destination == "/dev/dri")
        .cloned()
        .collect();
    assert_eq!(
        dri_ro,
        [(
            machine.dev.join("dri").display().to_string(),
            "/dev/dri".to_owned()
        )],
        "expected exactly one --ro-bind of the machine's dri folder onto /dev/dri: {read_only:?}"
    );
    read_only.retain(|(_, destination)| destination != "/dev/dri");
    for (source, destination) in &read_only {
        assert_eq!(source, destination);
        let allowed = ["/usr", "/sbin", "/etc/", "/sys/", "/var/cache/fontconfig"]
            .iter()
            .any(|prefix| source == prefix.trim_end_matches('/') || source.starts_with(prefix))
            || Path::new(source) == server;
        assert!(allowed, "the X server can read {source}: {read_only:?}");
        assert!(
            !source.starts_with("/home") || Path::new(source) == server,
            "the X server can read a home folder: {source}"
        );
        assert!(
            !source.starts_with("/run"),
            "the X server can reach a session socket below {source}"
        );
    }
    assert!(read_only.contains(&("/usr".to_owned(), "/usr".to_owned())));
    assert!(read_only.contains(&(server.display().to_string(), server.display().to_string())));
    assert!(
        arguments
            .windows(3)
            .any(|window| window == ["--symlink", "usr/lib", "/lib"]),
        "a merged /usr's link is not recreated: {arguments:?}"
    );

    let devices = pairs_after(&arguments, "--dev-bind")
        .into_iter()
        .map(|(_, destination)| destination)
        .collect::<Vec<_>>();
    assert_eq!(devices, ["/dev/dri/renderD128", "/dev/udmabuf"]);
    let environment = arguments
        .windows(3)
        .filter(|window| window[0] == "--setenv")
        .map(|window| (window[1].as_str(), window[2].as_str()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(environment.get("HOME"), Some(&"/tmp"));
    assert_eq!(environment.get("XDG_CACHE_HOME"), Some(&"/tmp/cache"));
    // The server writes a compiled keymap into its runtime directory when
    // the system's compiled-keymap directory is read-only, as it is here.
    assert_eq!(environment.get("XDG_RUNTIME_DIR"), Some(&"/run/x-server"));
    assert!(
        arguments
            .windows(4)
            .any(|window| window == ["--perms", "0700", "--dir", "/run/x-server"]),
        "the runtime directory is not the server's alone: {arguments:?}"
    );
}

#[test]
fn the_server_launch_keeps_every_argument_variable_and_descriptor_name_inside_bubblewrap() {
    let machine = Machine::with_devices(&["dri/"]);
    let server = Path::new("/opt/x/Xwayland");
    let mut launch = ChildCommand::new(Program::path(server));
    launch
        .arg(":64")
        .arg("-rootless")
        .arg("-wm")
        .arg(crate::spawner::ChildValue::number(
            crate::spawner::Slot::X_WINDOW_MANAGER,
        ))
        .env("PATH", "/usr/bin")
        .env(
            "WAYLAND_SOCKET",
            crate::spawner::ChildValue::number(crate::spawner::Slot::WAYLAND_CONNECTION),
        );
    confine_x_server_launch(&mut launch, server, &machine.host(), account().as_fd()).unwrap();
    assert!(
        matches!(launch.program(), Program::Path(path) if path == &machine.bubblewrap),
        "the launch does not start Bubblewrap"
    );
    let arguments = strings(&launch.rendered_arguments());
    let separator = arguments
        .iter()
        .position(|argument| argument == "--")
        .expect("Bubblewrap's options end with --");
    assert_eq!(
        arguments[separator + 1..],
        [
            server.display().to_string(),
            ":64".to_owned(),
            "-rootless".to_owned(),
            "-wm".to_owned(),
            crate::spawner::Slot::X_WINDOW_MANAGER.number().to_string(),
        ],
        "the server's own command changed inside the sandbox"
    );
    assert_eq!(
        arguments[separator - 3],
        "--ro-bind-data",
        "the sandbox gets no account entry: {arguments:?}"
    );
    assert!(arguments[separator - 2].parse::<u32>().is_ok());
    assert_eq!(arguments[separator - 1], "/etc/passwd");
    let environment = launch
        .rendered_environment()
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        environment.get(OsStr::new("WAYLAND_SOCKET")),
        Some(&OsString::from(
            crate::spawner::Slot::WAYLAND_CONNECTION
                .number()
                .to_string()
        ))
    );
}

#[test]
fn the_namespace_entry_starts_bubblewrap_where_the_host_package_installed_it() {
    let mut machine = Machine::with_devices(&[]);
    let entry = machine.bubblewrap.with_file_name("userns-exec");
    seeddesk_atomic_file::write(&entry, b"#!/bin/sh\nexec \"$@\"\n").unwrap();
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
    machine.userns_exec = entry.clone();
    let server = Path::new("/opt/x/Xwayland");
    let mut launch = ChildCommand::new(Program::path(server));
    confine_x_server_launch(&mut launch, server, &machine.host(), account().as_fd()).unwrap();
    assert!(matches!(launch.program(), Program::Path(path) if path == &entry));
    assert_eq!(
        launch.rendered_arguments().first(),
        Some(&machine.bubblewrap.clone().into_os_string())
    );
}

#[test]
fn a_machine_without_bubblewrap_starts_no_x_server() {
    let mut machine = Machine::with_devices(&[]);
    machine.bubblewrap = machine.bubblewrap.with_file_name("missing-bwrap");
    let server = Path::new("/opt/x/Xwayland");
    let mut launch = ChildCommand::new(Program::path(server));
    let error = confine_x_server_launch(&mut launch, server, &machine.host(), account().as_fd())
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("Bubblewrap is not installed"),
        "{error:#}"
    );
    assert!(
        matches!(launch.program(), Program::Path(path) if path == server),
        "a refused sandbox still changed the launch"
    );
}

#[test]
fn acceleration_is_judged_by_whether_the_server_offers_dri3_on_a_machine_with_a_card() {
    use XAcceleration::*;
    assert_eq!(XAcceleration::judge(true, true), Accelerated);
    assert_eq!(XAcceleration::judge(false, true), Accelerated);
    assert_eq!(XAcceleration::judge(false, false), NoGraphicsCard);
    assert_eq!(XAcceleration::judge(true, false), Unavailable);
}

#[test]
fn the_person_is_told_plainly_when_x11_programs_draw_without_the_card() {
    let DesktopEvent::OperationalNotice { summary, body } = x_acceleration_unavailable_notice()
    else {
        panic!("the notice is not an operational notice");
    };
    assert_eq!(summary, "X11 programs run without graphics acceleration");
    for fragment in [
        "could not use this computer's graphics card",
        "can be slow",
        "says why",
    ] {
        assert!(body.contains(fragment), "{body}");
    }
}

#[test]
fn the_sandbox_knows_only_the_account_the_server_runs_as() {
    assert_eq!(
        sandbox_account_entry("person", 1000, 1000).unwrap(),
        "person:x:1000:1000::/tmp:/usr/sbin/nologin\n"
    );
    for name in ["", "per:son", "per\nson"] {
        assert!(
            sandbox_account_entry(name, 1000, 1000).is_err(),
            "{name:?} made an entry"
        );
    }
}
