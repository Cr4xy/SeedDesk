use super::runtime_exports;
use super::*;

/// The directory below the session home whose contents the primary display
/// shows. Fixed rather than read from `user-dirs.dirs`, because SeedDesk has
/// one supported answer for where the desktop is.
pub(super) const DESKTOP_DIRECTORY_NAME: &str = "Desktop";
/// Hard cap on drawn desktop tiles: anti-aliased names emit hundreds of rectangles each in one
/// bounded-size broker composition, fitting with the bar up to ~150% scale before the detail ladder
/// sheds names. Extra entries remain accessible via the overflow tile.
pub(super) use seeddesk_shell_workspace::directory::MAX_DESKTOP_TILES;
pub(super) const DESKTOP_OPEN_INTERVAL: Duration = Duration::from_millis(400);
/// evdev BTN_LEFT, the button that opens a desktop entry. The same physical
/// button starts an edge resize; the two never contend, because a resize zone
/// stands on a window border and a desktop entry never does.
pub(super) const DESKTOP_OPEN_BUTTON: u32 = RESIZE_BUTTON;

pub(super) const DESKTOP_MARGIN: i32 = 16;
pub(super) const DESKTOP_TILE_WIDTH: i32 = 112;
pub(super) const DESKTOP_TILE_HEIGHT: i32 = 92;
pub(super) const DESKTOP_TILE_GAP: i32 = 4;
pub(super) const DESKTOP_LABEL_PADDING: i32 = 4;
pub(super) const DESKTOP_LABEL_LINES: usize = 2;
pub(super) const DESKTOP_LABEL_GAP: i32 = 6;
pub(super) const DESKTOP_ICON_TOP: i32 = 10;
pub(super) const DESKTOP_ICON_WIDTH: i32 = 32;
pub(super) const DESKTOP_ICON_HEIGHT: i32 = 26;

pub(super) fn folder_back_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.folder_back)
}
pub(super) fn folder_front_rgba() -> [u8; 4] {
    seed_rgba()
}
pub(super) fn file_page_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.file_page)
}
pub(super) fn file_mark_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.file_mark)
}
/// Outline-only hover marker around the tile under the pointer: the desktop has no selection state
/// (a press only opens or no-ops), and an outline avoids obscuring the icon or label.
pub(super) fn desktop_hover_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.desktop_hover)
}

pub(super) use seeddesk_shell_workspace::directory::*;

thread_local! {
    /// Source collector `Arc` that [`WARNINGS`] was derived from; collectors only replace the `Arc`
    /// on snapshot changes, so pointer identity skips reconciliation and filtering during ordinary
    /// input.
    pub(super) static RAW_WARNINGS: RefCell<Option<Arc<warnings::WarningSnapshot>>> = const { RefCell::new(None) };
    /// The bounded warning snapshot used throughout the request being
    /// answered.  Like the tray, it is taken once so layout, hit testing, and
    /// drawing cannot each observe a different collector update.
    pub(super) static WARNINGS: RefCell<Arc<Vec<Warning>>> = RefCell::new(Arc::new(Vec::new()));
    static WARNING_CONTROLS: RefCell<seeddesk_ui::moved_controls::MovedControls<WarningControl, Rect, Option<String>>> = RefCell::new(Default::default());
    #[cfg(test)]
    pub(super) static HELD_WARNINGS: Cell<bool> = const { Cell::new(false) };
    /// Snapshotted once per request while the host thread updates so layout, hit-testing, and
    /// drawing agree.
    pub(super) static TRAY: RefCell<Rc<Vec<PublishedIcon>>> = RefCell::new(Rc::new(Vec::new()));
    pub(super) static TRAY_CHANGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the host says a program's icon is still moving, as of this
    /// request. Taken with the tray itself, so every composition of one
    /// request agrees about it.
    pub(super) static TRAY_MOVING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    #[cfg(test)]
    pub(super) static HELD_TRAY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Kept outside GenerationState because menu rows live in this process's host, keeping broker
    /// state cross-generation compatible.
    pub(super) static TRAY_MENU: RefCell<Option<TrayMenu>> = const { RefCell::new(None) };
    pub(super) static DESKTOP: RefCell<Option<DesktopDirectory>> = const { RefCell::new(None) };
    /// Last desktop-entry press for double-press detection; kept outside desktop state so reloads
    /// do not tie an in-progress double-click to desktop persistence (forgetting it only costs a
    /// click).
    pub(super) static DESKTOP_PRESS: RefCell<Option<(Vec<u8>, InputTime)>> = const { RefCell::new(None) };
    /// Last title-bar strip press for double-press maximize/restore; kept outside desktop state for
    /// the same reason as [`DESKTOP_PRESS`].
    pub(super) static TITLE_BAR_PRESS: RefCell<Option<TitleBarPress>> = const { RefCell::new(None) };
    /// Last client-drawn title-bar move press for double-press detection; kept separate from
    /// [`TITLE_BAR_PRESS`] because shell-resolved presses and client move requests are
    /// armed/answered independently and must not consume each other.
    pub(super) static CLIENT_TITLE_BAR_PRESS: RefCell<Option<ClientTitleBarPress>> =
        const { RefCell::new(None) };
    /// The time carried by the current physical button event. Request handling
    /// and observation never manufacture an input clock reading.
    pub(super) static POINTER_SOURCE_TIME: Cell<Option<InputTime>> = const { Cell::new(None) };
}

/// Adopts the broker's session home and creates `~/Desktop` if missing: an unused desktop is empty
/// rather than absent and needs the directory to exist so files can be placed in it.
pub(super) fn adopt_session_home(session_home: &str) -> Result<()> {
    // Broker starts this process with an empty environment, so forward `session_home` to the
    // desktop-entry, file-chooser, theme-bundle, and warning scans that read user data directories.
    program::adopt_session_home(Path::new(session_home));
    super::file_chooser::adopt_session_documents(Path::new(session_home));
    warnings::adopt_session_home(Path::new(session_home));
    seeddesk_ui::appearance::theme::repository::adopt_session_home(Path::new(session_home));
    let _ = SESSION_HOME.set(PathBuf::from(session_home));
    let path = Path::new(session_home).join(DESKTOP_DIRECTORY_NAME);
    #[cfg(not(test))]
    let worker = {
        let path = path.clone();
        let mut read_at = None;
        super::desktop_reader::DesktopReader::start(
            "desktop-directory-reader",
            move |request: DesktopRead| DesktopReadResult {
                epoch: request.epoch,
                listing: read_desktop_snapshot(&path, &mut read_at, request.force),
            },
        )
    };
    // Tests inject completions explicitly instead of depending on a worker's
    // scheduling. The real reader and filesystem operation are tested apart.
    #[cfg(test)]
    let worker = None;
    DESKTOP.with(|desktop| {
        *desktop.borrow_mut() = Some(DesktopDirectory {
            path,
            entries: Rc::new(Vec::new()),
            total: 0,
            available: Rc::new(Vec::new()),
            held: seeddesk_ui::stable_list::StableList::default(),
            epoch: 1,
            pending: None,
            polled: None,
            worker,
            unavailable: None,
        });
    });
    refresh_desktop_directory();
    adopt_session_bus()?;
    adopt_session_sound();
    // The machine's own network and Bluetooth services, followed for as long
    // as this generation is the desktop and whether or not anybody ever opens
    // a control window.
    crate::system_status::adopt();
    Ok(())
}

/// Connects to the session sound server for volume keys and panel readings; needs no path argument
/// because privileges were already dropped to the session user owning the runtime directory.
pub(super) fn adopt_session_sound() {
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    sound::adopt(uid);
    crate::camera::adopt(uid);
    crate::open_devices::adopt();
}

/// Session home from the broker handshake (used for recordings and user paths); because the broker
/// starts generations with an empty environment, this is the only way to locate user files.
pub(super) static SESSION_HOME: OnceLock<PathBuf> = OnceLock::new();

pub(super) fn session_home() -> Option<&'static Path> {
    SESSION_HOME.get().map(PathBuf::as_path)
}

/// The account this session belongs to, as the broker named it in the
/// handshake. The lock screen shows it, so whoever is standing in front of a
/// locked machine can see whose passphrase it is asking for.
pub(super) static SESSION_USER: OnceLock<String> = OnceLock::new();

pub(super) fn adopt_session_user(session_user: &str) {
    let _ = SESSION_USER.set(session_user.to_owned());
}

/// SeedDesk's checkout directory as the broker stated it in the handshake.
static SEEDDESK_CHECKOUT: OnceLock<PathBuf> = OnceLock::new();

/// Real paths of the session's protected places from the most recent
/// [`protected_places`] build, read without filesystem I/O on the UI thread.
static PROTECTED_REAL_PATHS: std::sync::RwLock<Vec<Vec<u8>>> = std::sync::RwLock::new(Vec::new());

#[cfg(test)]
thread_local! {
    static TEST_PROTECTED_PLACES: RefCell<Option<seeddesk_core::protected_places::ProtectedPlaces>> =
        const { RefCell::new(None) };
    static TEST_PROTECTED_REAL_PATHS: RefCell<Option<Vec<Vec<u8>>>> =
        const { RefCell::new(None) };
}

/// Adopts the checkout path the broker named in `Hello`, and starts the
/// session's first protected-places scan on a background thread so
/// [`cached_protected_real_paths`] is warm before the first file chooser opens.
pub(super) fn adopt_seeddesk_checkout(checkout: Option<&[u8]>) {
    if let Some(bytes) = checkout {
        let path = PathBuf::from(OsStr::from_bytes(bytes));
        if path.is_absolute() {
            let _ = SEEDDESK_CHECKOUT.set(path);
        }
    }
    #[cfg(not(test))]
    {
        let _ = std::thread::Builder::new()
            .name("protected-places-warm".into())
            .spawn(|| {
                let _ = protected_places();
            });
    }
}

/// Builds SeedDesk's protected places for this session on a worker thread and
/// refreshes [`cached_protected_real_paths`]. Returns an empty set while
/// [`session_home`] is unset.
pub(super) fn protected_places() -> seeddesk_core::protected_places::ProtectedPlaces {
    #[cfg(test)]
    if let Some(places) = TEST_PROTECTED_PLACES.with(|cell| cell.borrow().clone()) {
        return places;
    }
    let Some(home) = session_home() else {
        return seeddesk_core::protected_places::ProtectedPlaces::default();
    };
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    let (places, errors) = seeddesk_core::protected_places::ProtectedPlaces::for_session(
        home,
        uid,
        SEEDDESK_CHECKOUT.get().map(PathBuf::as_path),
    );
    for error in errors {
        eprintln!("desktop: could not read one protected-places source: {error:#}");
    }
    let real: Vec<Vec<u8>> = places
        .real_paths()
        .into_iter()
        .map(|path| path.into_os_string().into_vec())
        .collect();
    if let Ok(mut guard) = PROTECTED_REAL_PATHS.write() {
        *guard = real;
    }
    places
}

/// The real paths of SeedDesk's protected places cached by the latest
/// [`protected_places`] build (empty until the first build finishes).
pub(super) fn cached_protected_real_paths() -> Vec<Vec<u8>> {
    #[cfg(test)]
    if let Some(paths) = TEST_PROTECTED_REAL_PATHS.with(|cell| cell.borrow().clone()) {
        return paths;
    }
    PROTECTED_REAL_PATHS
        .read()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

/// Installs thread-local protected places for desktop unit tests, and updates
/// [`cached_protected_real_paths`] from them.
#[cfg(test)]
pub(super) fn set_test_protected_places(
    places: Option<seeddesk_core::protected_places::ProtectedPlaces>,
) {
    let real = places.as_ref().map(|places| {
        places
            .real_paths()
            .into_iter()
            .map(|path| path.into_os_string().into_vec())
            .collect()
    });
    TEST_PROTECTED_PLACES.with(|cell| *cell.borrow_mut() = places);
    TEST_PROTECTED_REAL_PATHS.with(|cell| *cell.borrow_mut() = real);
}

/// The session's account name, or an empty string before the handshake.
pub(super) fn session_user() -> &'static str {
    SESSION_USER.get().map_or("", String::as_str)
}

/// The successfully prepared configuration, used to admit autostart work.
/// Launch declarations name the planned path before preparation is allowed.
pub(super) static SESSION_BUS_CONFIG: OnceLock<PathBuf> = OnceLock::new();

pub(super) static SESSION_RUNTIME_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// The service directory named ahead of the machine's own on every private
/// application bus. Kept beside the root because the services that republish
/// themselves should not have to agree separately on its spelling.
pub(super) static SESSION_BUS_SERVICES: OnceLock<PathBuf> = OnceLock::new();

/// Prepares the shared directory for per-app session buses, exports
/// portal/notification/session-manager/keyring-relay and document/permission-portal services (so
/// sandboxed FileChooser capabilities work), and starts tray watching.
/// Preparation failures must abort candidate initialization because the launch registry already
/// names these paths and later holder launches would break.
pub(super) fn adopt_session_bus() -> Result<()> {
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    let root = session_runtime_root(uid);
    adopt_session_bus_at(root, uid)
}

fn adopt_session_bus_at(root: PathBuf, uid: u32) -> Result<()> {
    let directory = root.join(SESSION_BUS_DIRECTORY);
    let configuration = root
        .join(runtime_exports::CATALOG)
        .join(SESSION_BUS_CONFIGURATION);
    use std::os::unix::fs::DirBuilderExt;
    let prepared = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .and_then(|()| fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)))
        .map_err(anyhow::Error::from)
        .and_then(|()| {
            // These declarations have immutable, content-addressed names.
            // Preparing one neither changes active discovery nor replaces an
            // older holder's data. Retain them for the whole session.
            cooperation::publish(&root)?;
            Ok(root.join(runtime_exports::CATALOG).join("services"))
        });
    let services = match prepared {
        Ok(services) => services,
        Err(error) => {
            eprintln!(
                "session_bus_unavailable path={} error={error:#}",
                configuration.display()
            );
            return Err(error).with_context(|| {
                format!(
                    "prepare application session bus configuration {}",
                    configuration.display()
                )
            });
        }
    };
    runtime_exports::watch_login_bus(uid);
    let _ = SESSION_BUS_CONFIG.set(configuration);
    let _ = SESSION_RUNTIME_ROOT.set(root);
    let _ = SESSION_BUS_SERVICES.set(services);
    if let Some(root) = SESSION_RUNTIME_ROOT.get() {
        notifications::adopt(uid, root).context("prepare the notification host")?;
    }
    tray::adopt(
        uid,
        u32::try_from(TRAY_INLAY_SIZE).expect("a tray icon box is a positive size"),
    );
    // The media keys are answered from the same directory: a player says
    // what it is playing on the same bus a program offers its tray icon on.
    media::adopt(uid);
    media::watch(directory.clone());
    #[cfg(not(test))]
    let launches = PathBuf::from(seeddesk_core::launches::ROOT);
    #[cfg(test)]
    let launches = directory.join("test-launches");
    tray::watch(directory, launches);
    Ok(())
}

pub(super) fn prepare_session_bus(
    root: &Path,
    uid: u32,
    publish_documents: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let services = appearance::publish(root)?;
    cooperation::publish(root)?;
    if let Err(error) = publish_documents(&services) {
        eprintln!("document_access_unavailable error={error:#}");
        if let Err(error) = crate::portal_documents::publish_unavailable(&services) {
            eprintln!("document_activation_unpublished error={error:#}");
        }
    }
    session_manager::publish(root, &services)?;
    keyring::publish(root, &services, uid)?;
    accessibility::publish(root, &services, uid)?;
    notifications::publish(root, &services)?;
    publish_reserved_monitor_refusals(&services)?;
    write_session_bus_configuration(
        &root.join(SESSION_BUS_DIRECTORY),
        &services,
        &root.join(SESSION_BUS_CONFIGURATION),
    )?;
    write_sandbox_bus_configuration(&services, &root.join(SANDBOX_BUS_CONFIGURATION))?;
    Ok(services)
}

#[cfg(test)]
mod document_failure_tests {
    use super::*;
    use crate::dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};

    struct Bus(std::process::Child);

    impl Bus {
        fn start(configuration: &Path, socket: &Path) -> Self {
            Self::start_in(configuration, socket, None)
        }

        fn start_in(configuration: &Path, socket: &Path, data: Option<&Path>) -> Self {
            let bus = Bus(std::process::Command::new("/usr/bin/dbus-daemon")
                .envs(data.map(|data| ("XDG_DATA_HOME", data)))
                .args([
                    "--nofork",
                    "--nopidfile",
                    &format!("--config-file={}", configuration.display()),
                    &format!("--address=unix:path={}", socket.display()),
                ])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap());
            assert!(Connection::wait_until_listening(socket));
            bus
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn refused(error: &anyhow::Error) -> bool {
        error
            .downcast_ref::<crate::dbus::RemoteRefusal>()
            .is_some_and(crate::dbus::RemoteRefusal::access_denied)
    }

    #[test]
    fn failed_bus_preparation_refuses_session_adoption() {
        // A file in place of the declared runtime directory cannot contain
        // bus.conf. Exercise the same adoption used by bound initialization,
        // with an owned path so no session host or watcher can be started.
        let blocker = tempfile::NamedTempFile::new().unwrap();
        // SAFETY: getuid always succeeds and reads nothing outside the caller.
        let error =
            adopt_session_bus_at(blocker.path().to_owned(), unsafe { libc::getuid() }).unwrap_err();
        assert!(error
            .to_string()
            .contains("application session bus configuration"));
        assert!(error
            .chain()
            .any(|cause| cause.downcast_ref::<std::io::Error>().is_some()));
        assert!(blocker.path().is_file());
    }

    #[test]
    fn private_application_buses_refuse_competing_gvfs_owners() {
        let root = tempfile::tempdir().unwrap();
        let configuration = root.path().join("application-bus.conf");
        let socket = root.path().join("application-bus");
        write_session_bus_configuration(
            &root.path().join("sockets"),
            &root.path().join("services"),
            &configuration,
        )
        .unwrap();
        let _bus = Bus::start(&configuration, &socket);
        // SAFETY: getuid only reads this process's identity.
        let mut client = Connection::open(&socket, unsafe { libc::getuid() }).unwrap();
        for name in [
            "org.gtk.vfs.Daemon",
            "org.gtk.vfs.MTPVolumeMonitor",
            "org.gtk.vfs.GPhoto2VolumeMonitor",
        ] {
            let serial = client
                .send(
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                        .with_body(vec![Value::Str(name.into()), Value::Uint32(0)]),
                )
                .unwrap();
            let error = client.await_reply(serial).unwrap_err();
            assert!(
                error.to_string().contains("AccessDenied"),
                "{name}: {error:#}"
            );
        }
        let serial = client
            .send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName").with_body(vec![
                    Value::Str("org.gtk.vfs.Metadata".into()),
                    Value::Uint32(0),
                ]),
            )
            .unwrap();
        assert_eq!(
            client.await_reply(serial).unwrap().body,
            vec![Value::Uint32(1)],
        );
    }

    /// Every application bus must actively refuse reserved monitors instead of activating the
    /// distro's monitor: a distro monitor that fails to acquire its name stays running and hangs
    /// the caller.
    #[test]
    fn application_buses_refuse_to_start_a_reserved_monitor_without_waiting() {
        let root = tempfile::tempdir().unwrap();
        prepare_session_bus(root.path(), 4294967294, |_| Ok(())).unwrap();
        let data = root.path().join("data");
        let installed = data.join("dbus-1/services");
        fs::create_dir_all(&installed).unwrap();
        let started = root.path().join("the-distribution-monitor-ran");
        for name in RESERVED_MONITORS {
            seeddesk_atomic_file::write(
                installed.join(format!("{name}.service")),
                format!(
                    "[D-BUS Service]\nName={name}\nExec=/usr/bin/touch {}\n",
                    started.display()
                ),
            )
            .unwrap();
        }
        for configuration in [SESSION_BUS_CONFIGURATION, SANDBOX_BUS_CONFIGURATION] {
            let socket = root.path().join(format!("{configuration}.socket"));
            let _bus = Bus::start_in(&root.path().join(configuration), &socket, Some(&data));
            // SAFETY: getuid only reads this process's identity.
            let mut client = Connection::open(&socket, unsafe { libc::getuid() }).unwrap();
            for name in RESERVED_MONITORS {
                let serial = client
                    .send(
                        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName")
                            .with_body(vec![Value::Str(name.into()), Value::Uint32(0)]),
                    )
                    .unwrap();
                let error = client.await_reply(serial).unwrap_err();
                assert!(
                    error.to_string().contains("Spawn.ChildExited"),
                    "{configuration}: {name}: {error:#}"
                );
            }
        }
        assert!(!started.exists());
    }

    #[test]
    fn the_sandbox_bus_delivers_a_reply_serial_only_as_the_answer_to_a_call_made() {
        let root = tempfile::tempdir().unwrap();
        let services = root.path().join("services");
        fs::create_dir(&services).unwrap();
        let configuration = root.path().join("sandbox-bus.conf");
        let socket = root.path().join("sandbox-bus");
        write_sandbox_bus_configuration(&services, &configuration).unwrap();
        let _bus = Bus::start(&configuration, &socket);
        // SAFETY: getuid only reads this process's identity.
        let uid = unsafe { libc::getuid() };
        let mut caller = Connection::open(&socket, uid).unwrap();
        let mut program = Connection::open(&socket, uid).unwrap();
        let mut hidden = Connection::open(&socket, uid).unwrap();
        for (connection, name) in [
            (&mut program, "org.example.Program"),
            (&mut hidden, "org.example.Hidden"),
        ] {
            let serial = connection
                .send(
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                        .with_body(vec![Value::Str(name.into()), Value::Uint32(0)]),
                )
                .unwrap();
            assert_eq!(
                connection.await_reply(serial).unwrap().body,
                vec![Value::Uint32(1)]
            );
        }
        let read_until = |connection: &mut Connection, member: &str| {
            let mut read = Vec::new();
            loop {
                for message in connection.receive().unwrap() {
                    let found = message.member.as_deref() == Some(member);
                    read.push(message);
                    if found {
                        return read;
                    }
                }
                connection.wait(None);
            }
        };
        let call = |connection: &mut Connection, destination: &str, member: &str| {
            let serial = connection
                .send(Message::call(destination, "/", "org.example.Test", member))
                .unwrap();
            connection.flush().unwrap();
            serial
        };

        let pending = call(&mut caller, "org.example.Program", "Pending");
        let pending_call = read_until(&mut program, "Pending").pop().unwrap();
        assert_eq!(pending_call.serial, pending);

        let mut forged = Message::call("org.example.Hidden", "/", "org.example.Test", "Forged");
        forged.reply_serial = Some(pending);
        let serial = program.send(forged).unwrap();
        let error = program.await_reply(serial).unwrap_err();
        assert!(refused(&error), "{error:#}");
        let mut forged = Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "ListNames");
        forged.reply_serial = Some(pending);
        let serial = program.send(forged).unwrap();
        let error = program.await_reply(serial).unwrap_err();
        assert!(refused(&error), "{error:#}");

        let unanswered = call(&mut caller, "org.example.Hidden", "Unanswered");
        let read = read_until(&mut hidden, "Unanswered");
        assert!(read
            .iter()
            .all(|message| message.member.as_deref() != Some("Forged")));
        let unanswered_call = read.last().unwrap();
        program
            .send(Message::reply_to(
                unanswered_call,
                vec![Value::Str("not the answer".into())],
            ))
            .unwrap();
        // The bus keeps one sender's messages in order, so whatever it
        // delivered of the reply arrives before this.
        program
            .send(
                Message::call(caller.unique_name(), "/", "org.example.Test", "Barrier")
                    .without_reply(),
            )
            .unwrap();
        program.flush().unwrap();
        assert!(read_until(&mut caller, "Barrier")
            .iter()
            .all(|message| message.reply_serial != Some(unanswered)));
        hidden
            .send(Message::reply_to(
                unanswered_call,
                vec![Value::Str("answered".into())],
            ))
            .unwrap();
        hidden.flush().unwrap();
        assert_eq!(
            caller.await_reply(unanswered).unwrap().body,
            vec![Value::Str("answered".into())]
        );

        program
            .send(Message::reply_to(
                &pending_call,
                vec![Value::Str("real".into())],
            ))
            .unwrap();
        program.flush().unwrap();
        assert_eq!(
            caller.await_reply(pending).unwrap().body,
            vec![Value::Str("real".into())]
        );
        let ordinary = call(&mut program, "org.example.Hidden", "Ordinary");
        let ordinary_call = read_until(&mut hidden, "Ordinary").pop().unwrap();
        hidden
            .send(Message::reply_to(
                &ordinary_call,
                vec![Value::Str("ordinary".into())],
            ))
            .unwrap();
        hidden.flush().unwrap();
        assert_eq!(
            program.await_reply(ordinary).unwrap().body,
            vec![Value::Str("ordinary".into())]
        );
    }

    #[test]
    fn a_document_helper_failure_preserves_the_other_private_bus_services() {
        let root = tempfile::tempdir().unwrap();
        let services = prepare_session_bus(root.path(), 4294967294, |_| {
            anyhow::bail!("unsafe fixture helper")
        })
        .unwrap();
        // The shared launcher prefix must resolve the files preparation
        // actually made, including the socket directory the bus listens in.
        let configuration = root.path().join(SESSION_BUS_CONFIGURATION);
        let registry = cooperation::registry_path(root.path());
        let prefix = session_bus_literal_arguments_for(Some(&configuration), Some(&registry), None);
        let literal = |index: usize| prefix[index].as_str();
        let declared_configuration = literal(0).strip_prefix("--config-file=").unwrap();
        let declared_directory = literal(1).strip_prefix("--socket-directory=").unwrap();
        assert!(Path::new(declared_configuration).is_file());
        assert!(Path::new(declared_directory).is_dir());
        assert!(fs::read_to_string(declared_configuration)
            .unwrap()
            .contains(&format!("<listen>unix:dir={declared_directory}</listen>")));
        let sandbox_configuration = literal(2).strip_prefix("--sandbox-config-file=").unwrap();
        let sandbox = fs::read_to_string(sandbox_configuration).unwrap();
        assert!(sandbox.contains(&format!("<servicedir>{}</servicedir>", services.display())));
        assert!(!sandbox.contains("<include"));
        assert!(!sandbox.contains("standard_session_servicedirs"));
        assert_eq!(literal(3), "--document-services");
        assert_eq!(literal(4), "--session-services");
        assert_eq!(
            literal(5),
            format!("--cooperation-registry={}", registry.display())
        );
        assert_eq!(literal(6), "--");
        assert!(services
            .join("org.freedesktop.Notifications.service")
            .is_file());
        assert!(services.join("org.gnome.SessionManager.service").is_file());
        for name in [
            "org.freedesktop.portal.Documents",
            "org.freedesktop.impl.portal.PermissionStore",
        ] {
            let entry = fs::read_to_string(services.join(format!("{name}.service"))).unwrap();
            assert!(entry.contains("Exec=/bin/false\n"));
        }
    }
}

#[cfg(not(test))]
pub(super) fn session_runtime_root(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}")).join(SESSION_RUNTIME_DIRECTORY)
}

/// Tests use a process-wide isolated runtime `TempDir` instead of `/run/user/{uid}` so tests never
/// hijack the live session's portal/keyring links or leak live tray icons into test bars;
/// `OnceLock` keeps it alive as long as hosts watch it.
#[cfg(test)]
pub(super) fn session_runtime_root(_uid: u32) -> PathBuf {
    static ROOT: OnceLock<tempfile::TempDir> = OnceLock::new();
    ROOT.get_or_init(|| tempfile::tempdir().expect("a runtime directory to publish into"))
        .path()
        .join(SESSION_RUNTIME_DIRECTORY)
}

/// services precedes system dirs so our portal/refusal files win activation; GVfs is denied to
/// avoid competing USB/MTP grabs.
pub(super) fn write_session_bus_configuration(
    directory: &Path,
    services: &Path,
    configuration: &Path,
) -> Result<()> {
    fs::create_dir_all(directory)
        .with_context(|| format!("prepare the session bus directory {}", directory.display()))?;
    // The sockets in it are how a program is reached, so nothing outside this
    // session may so much as list them.
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("close the session bus directory {}", directory.display()))?;
    seeddesk_atomic_file::write(
        configuration,
        format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n\
             \x20\"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
             <busconfig>\n\
             \x20 <servicedir>{}</servicedir>\n\
             \x20 <include>{DBUS_SESSION_CONFIG_PATH}</include>\n\
             \x20 <policy context=\"default\">\n\
             {GVFS_OWNER_POLICY}\
             \x20 </policy>\n\
             \x20 <listen>unix:dir={}</listen>\n\
             </busconfig>\n",
            services.display(),
            directory.display()
        ),
    )
    .with_context(|| {
        format!(
            "write the session bus configuration {}",
            configuration.display()
        )
    })
}

/// Remote GVfs activation is reserved for the session owner on every launch's
/// bus; see [`write_session_bus_configuration`].
const GVFS_OWNER_POLICY: &str = "\x20\x20 <deny own=\"org.gtk.vfs.Daemon\"/>\n\
     \x20\x20 <deny send_destination=\"org.gtk.vfs.Daemon\"/>\n\
     \x20\x20 <deny own=\"org.gtk.vfs.MTPVolumeMonitor\"/>\n\
     \x20\x20 <deny send_destination=\"org.gtk.vfs.MTPVolumeMonitor\"/>\n\
     \x20\x20 <deny own=\"org.gtk.vfs.GPhoto2VolumeMonitor\"/>\n\
     \x20\x20 <deny send_destination=\"org.gtk.vfs.GPhoto2VolumeMonitor\"/>\n";

/// Monitors from GVFS_OWNER_POLICY that hang on name denial (unlike gvfsd), stalling callers until
/// timeout.
const RESERVED_MONITORS: [&str; 2] = [
    "org.gtk.vfs.MTPVolumeMonitor",
    "org.gtk.vfs.GPhoto2VolumeMonitor",
];

/// Shadow distro service files with an exiting stub so app buses fail fast; session GVfs uses its
/// own bus.
pub(super) fn publish_reserved_monitor_refusals(services: &Path) -> Result<()> {
    for name in RESERVED_MONITORS {
        seeddesk_atomic_file::write(
            services.join(format!("{name}.service")),
            format!("[D-BUS Service]\nName={name}\nExec=/bin/false\n"),
        )
        .with_context(|| format!("write the refusal for {name}"))?;
    }
    Ok(())
}

/// Omit eavesdrop so dbus-daemon rejects forged reply serials; dummy listen address is overridden
/// by holder --address.
pub(super) fn write_sandbox_bus_configuration(services: &Path, configuration: &Path) -> Result<()> {
    seeddesk_atomic_file::write(
        configuration,
        format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n\
             \x20\"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
             <busconfig>\n\
             \x20 <type>session</type>\n\
             \x20 <keep_umask/>\n\
             \x20 <listen>unix:tmpdir=/tmp</listen>\n\
             \x20 <auth>EXTERNAL</auth>\n\
             \x20 <servicedir>{}</servicedir>\n\
             \x20 <policy context=\"default\">\n\
             \x20\x20 <allow send_destination=\"*\"/>\n\
             \x20\x20 <allow receive_sender=\"*\"/>\n\
             \x20\x20 <allow own=\"*\"/>\n\
             {GVFS_OWNER_POLICY}\
             \x20 </policy>\n\
             \x20 <limit name=\"max_incoming_bytes\">1000000000</limit>\n\
             \x20 <limit name=\"max_incoming_unix_fds\">250000000</limit>\n\
             \x20 <limit name=\"max_outgoing_bytes\">1000000000</limit>\n\
             \x20 <limit name=\"max_outgoing_unix_fds\">250000000</limit>\n\
             \x20 <limit name=\"max_message_size\">1000000000</limit>\n\
             \x20 <limit name=\"service_start_timeout\">120000</limit>\n\
             \x20 <limit name=\"auth_timeout\">240000</limit>\n\
             \x20 <limit name=\"pending_fd_timeout\">150000</limit>\n\
             \x20 <limit name=\"max_completed_connections\">100000</limit>\n\
             \x20 <limit name=\"max_incomplete_connections\">10000</limit>\n\
             \x20 <limit name=\"max_connections_per_user\">100000</limit>\n\
             \x20 <limit name=\"max_pending_service_starts\">10000</limit>\n\
             \x20 <limit name=\"max_names_per_connection\">50000</limit>\n\
             \x20 <limit name=\"max_match_rules_per_connection\">50000</limit>\n\
             \x20 <limit name=\"max_replies_per_connection\">50000</limit>\n\
             </busconfig>\n",
            services.display(),
        ),
    )
    .with_context(|| {
        format!(
            "write the sandboxed application bus configuration {}",
            configuration.display()
        )
    })
}

pub(super) fn session_bus_arguments(successful_program_exit: Option<i32>) -> Vec<ApplicationValue> {
    session_bus_literal_arguments(successful_program_exit)
        .into_iter()
        .map(|text| ApplicationValue::Literal { text })
        .collect()
}

/// Typed launchers accept only a fixed prefix, never execution parameters.
pub(super) fn session_bus_literal_arguments(successful_program_exit: Option<i32>) -> Vec<String> {
    // Hello declares the launch recipe before binding permits live services.
    // Use the same planned paths that bound initialization must prepare.
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let root = session_runtime_root(unsafe { libc::getuid() });
    let configuration = root
        .join(runtime_exports::CATALOG)
        .join(SESSION_BUS_CONFIGURATION);
    let registry = cooperation::registry_path(&root);
    session_bus_literal_arguments_for(
        Some(&configuration),
        Some(&registry),
        successful_program_exit,
    )
}

pub(super) fn session_bus_literal_arguments_for(
    configuration: Option<&Path>,
    cooperation_registry: Option<&Path>,
    successful_program_exit: Option<i32>,
) -> Vec<String> {
    let mut arguments = Vec::new();
    if let Some(configuration) = configuration {
        arguments.push(format!("--config-file={}", configuration.display()));
        if let Some(parent) = configuration.parent() {
            let parent = if parent
                .file_name()
                .is_some_and(|name| name == runtime_exports::CATALOG)
            {
                parent.parent().unwrap_or(parent)
            } else {
                parent
            };
            arguments.push(format!(
                "{}{}",
                crate::session_bus_contract::SOCKET_DIRECTORY_ARGUMENT_PREFIX,
                parent.join(SESSION_BUS_DIRECTORY).display()
            ));
        }
        if let Some(parent) = configuration.parent() {
            arguments.push(format!(
                "{}{}",
                crate::session_bus_contract::SANDBOX_CONFIGURATION_ARGUMENT_PREFIX,
                parent.join(SANDBOX_BUS_CONFIGURATION).display()
            ));
        }
        arguments.push(DOCUMENT_SERVICES_ARGUMENT.to_owned());
        arguments.push(crate::session_bus_contract::SESSION_SERVICES_ARGUMENT.to_owned());
    }
    if let Some(registry) = cooperation_registry {
        arguments.push(format!(
            "{}{}",
            crate::session_bus_contract::COOPERATION_REGISTRY_ARGUMENT_PREFIX,
            registry.display()
        ));
    }
    if let Some(status) = successful_program_exit {
        arguments.push(format!("{SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX}{status}"));
    }
    arguments.push("--".to_owned());
    arguments
}

#[cfg(test)]
mod private_bus_argument_tests {
    use super::*;

    #[test]
    fn generation_bus_arguments_name_only_the_private_socket_directory() {
        let arguments = session_bus_literal_arguments_for(
            Some(Path::new("/run/user/1000/seeddesk/bus.conf")),
            Some(Path::new("/run/user/1000/seeddesk/cooperation.json")),
            Some(137),
        );
        assert_eq!(
            arguments,
            [
                "--config-file=/run/user/1000/seeddesk/bus.conf",
                "--socket-directory=/run/user/1000/seeddesk/bus",
                "--sandbox-config-file=/run/user/1000/seeddesk/sandbox-bus.conf",
                "--document-services",
                "--session-services",
                "--cooperation-registry=/run/user/1000/seeddesk/cooperation.json",
                "--successful-program-exit=137",
                "--",
            ]
            .map(str::to_owned)
            .to_vec()
        );
        assert_eq!(
            session_bus_literal_arguments_for(None, None, None),
            vec!["--".to_owned()]
        );
    }
}

/// Snapshots the tray host's current icons for this request; if the session lacked a runtime
/// directory for buses and has no host, leaves the list empty.
pub(super) fn refresh_tray() {
    let _ = refresh_tray_with_change();
}

pub(super) fn refresh_tray_with_change() -> bool {
    // Tests holding a synthetic tray must bypass the shared in-process host thread, which another
    // test's handshake may have started against empty real buses.
    #[cfg(test)]
    if HELD_TRAY.with(std::cell::Cell::get) {
        return false;
    }
    if let Some(items) = tray::snapshot() {
        let changed = TRAY.with(|tray| {
            let mut tray = tray.borrow_mut();
            let changed = *tray.as_ref() != items;
            TRAY_CHANGED.with(|flag| flag.set(changed));
            if changed {
                *tray = Rc::new(items);
            }
            changed
        });
        let moving = tray::moving();
        TRAY_MOVING.with(|flag| flag.set(moving));
        changed || moving
    } else {
        false
    }
}

pub(super) fn current_tray_rc() -> Rc<Vec<PublishedIcon>> {
    TRAY.with(|tray| Rc::clone(&tray.borrow()))
}

pub(super) fn current_warnings_arc() -> Arc<Vec<Warning>> {
    WARNINGS.with(|warnings| Arc::clone(&warnings.borrow()))
}

#[derive(Clone)]
pub(super) struct DesktopDirectorySnapshot {
    entries: Rc<Vec<DesktopEntry>>,
    total: usize,
    available: Rc<Vec<bool>>,
    unavailable: Option<String>,
}

impl PartialEq for DesktopDirectorySnapshot {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.entries, &other.entries)
            && self.total == other.total
            && Rc::ptr_eq(&self.available, &other.available)
            && self.unavailable == other.unavailable
    }
}

impl Eq for DesktopDirectorySnapshot {}

pub(super) fn desktop_directory_snapshot() -> Option<DesktopDirectorySnapshot> {
    DESKTOP.with(|desktop| {
        desktop
            .borrow()
            .as_ref()
            .map(|desktop| DesktopDirectorySnapshot {
                entries: Rc::clone(&desktop.entries),
                total: desktop.total,
                available: Rc::clone(&desktop.available),
                unavailable: desktop.unavailable.clone(),
            })
    })
}

pub(super) fn desktop_directory_empty() -> bool {
    DESKTOP.with(|desktop| {
        desktop
            .borrow()
            .as_ref()
            .is_none_or(|desktop| desktop.entries.is_empty() && desktop.total == 0)
    })
}

/// Chooses a new popup's output once on arrival (focused window, pointer, primary, then first) and
/// stores it on the record so subsequent focus changes do not move visible popups across monitors.
pub(super) fn notification_output(state: &DesktopState) -> usize {
    state
        .focused_window
        .and_then(|focused| {
            state
                .windows
                .iter()
                .find(|window| window.id == focused)
                .and_then(|window| window_screen(state, window.rectangle))
                .and_then(|screen| {
                    state
                        .outputs
                        .iter()
                        .position(|rectangle| *rectangle == screen.rectangle)
                })
        })
        .or_else(|| {
            state
                .outputs
                .iter()
                .position(|output| output.contains(state.pointer))
        })
        .or_else(|| primary_display(state))
        .unwrap_or(0)
}

/// Drains the bounded notification queue without ever waiting on an app or its bus; the 1Hz
/// wall-clock tick ensures an idle desktop still observes arrivals while input and shell wakes see
/// them sooner.
pub(super) fn refresh_notifications(state: &mut DesktopState) {
    const BATCH: usize = 64;
    let events = notifications::take_events_with_sources(BATCH);
    if events.is_empty() {
        return;
    }
    let generation = generation_state(state);
    let output = notification_output(state);
    // Suppress popups under lock/auth/capture so closing snip cannot leak new notifications into
    // the captured scene.
    let popup_suppressed = generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some();
    let persistent = persistent_state(state);
    let mut retired = Vec::new();
    update_generation_state(state, |generation| {
        for (event, source) in events {
            retired.extend(accept_application_notification(
                generation,
                &persistent,
                event,
                source,
                output,
                popup_suppressed,
            ));
            invalidate_notification_authority(generation);
        }
    });
    for key in retired {
        notifications::retire(&key);
    }
}

/// Takes the collector's latest complete snapshot for the request about to be
/// answered.  Nothing is changed before its first pass finishes; merely
/// starting a collector is not evidence that an earlier snapshot was empty.
pub(super) fn refresh_warnings(state: &mut DesktopState) -> bool {
    refresh_warnings_with_change(state).0
}

pub(super) fn refresh_warnings_with_change(state: &mut DesktopState) -> (bool, bool) {
    let mut changed = refresh_saved_settings_warning(state);
    changed |= refresh_background_work_warning(state);
    #[cfg(test)]
    if HELD_WARNINGS.with(Cell::get) {
        return (true, changed);
    }
    if let Some(snapshot) = warnings::snapshot() {
        let snapshot_changed = RAW_WARNINGS.with(|current| {
            current
                .borrow()
                .as_ref()
                .is_none_or(|current| !Arc::ptr_eq(current, &snapshot))
        });
        if snapshot_changed {
            set_warning_snapshot(state, snapshot);
            changed = true;
        }
        (true, changed)
    } else {
        (false, changed)
    }
}

pub(super) fn refresh_saved_settings_warning(state: &DesktopState) -> bool {
    let error = generation_state(state).preferences_read_error.clone();
    let expected = error.as_deref().map(warnings::Warning::saved_settings);
    WARNINGS.with(|warnings| {
        let mut held = warnings.borrow_mut();
        let existing_count = held.iter().filter(|w| w.is_saved_settings()).count();
        let matches = match &expected {
            None => existing_count == 0,
            Some(expected) => existing_count == 1 && held.first() == Some(expected),
        };
        if matches {
            return false;
        }
        let visible = Arc::make_mut(&mut held);
        visible.retain(|warning| !warning.is_saved_settings());
        if let Some(warning) = expected {
            visible.insert(0, warning);
        }
        true
    })
}

pub(super) fn refresh_background_work_warning(state: &DesktopState) -> bool {
    let unavailable = state.background_work_unavailable.clone();
    let expected = unavailable
        .as_ref()
        .map(|unavailable| warnings::Warning::background_work_unavailable(&unavailable.reason));
    WARNINGS.with(|warnings| {
        let mut held = warnings.borrow_mut();
        let existing_count = held
            .iter()
            .filter(|w| w.is_background_work_unavailable())
            .count();
        let target_index = usize::from(held.first().is_some_and(Warning::is_saved_settings));
        let matches = match &expected {
            None => existing_count == 0,
            Some(expected) => existing_count == 1 && held.get(target_index) == Some(expected),
        };
        if matches {
            return false;
        }
        let visible = Arc::make_mut(&mut held);
        visible.retain(|warning| !warning.is_background_work_unavailable());
        if let Some(warning) = expected {
            let index = usize::from(visible.first().is_some_and(Warning::is_saved_settings));
            visible.insert(index, warning);
        }
        true
    })
}

/// Reconciles durable user dismissals with a complete snapshot: a dismissal persists only while its
/// source keeps publishing that identity, so once absent, a later recurrence becomes visible again.
pub(super) fn set_warning_snapshot(
    state: &mut DesktopState,
    snapshot: Arc<warnings::WarningSnapshot>,
) {
    let previous = persistent_state(state).deleted_warnings.clone();
    let deleted = snapshot.reconcile_deletions(&previous);
    // Equality of identities deliberately ignores legacy source information;
    // serialization also notices the source learned from a returning row.
    if serde_json::to_value(&deleted).ok() != serde_json::to_value(&previous).ok() {
        update_persistent_state(state, |persistent| {
            persistent.deleted_warnings.clone_from(&deleted);
        });
    }
    let mut visible: Vec<Warning> = snapshot
        .iter()
        .filter(|warning| {
            // The broker's live `background_work_unavailable` state supersedes
            // the root spawner's static notice file so Retry clears it cleanly.
            !warning.is_spawner_background_unavailable() && !deleted.contains(&warning.identity())
        })
        .cloned()
        .collect();
    if let Some(unavailable) = &state.background_work_unavailable {
        visible.insert(
            0,
            warnings::Warning::background_work_unavailable(&unavailable.reason),
        );
    }
    if let Some(reason) = &generation_state(state).preferences_read_error {
        visible.insert(0, warnings::Warning::saved_settings(reason));
    }
    WARNINGS.with(|warnings| *warnings.borrow_mut() = Arc::new(visible));
    RAW_WARNINGS.with(|current| *current.borrow_mut() = Some(snapshot));
    warnings::publish_dismissals(warning_dismissal_update(state));
}

pub(super) fn warning_dismissal_update(state: &DesktopState) -> warnings::DismissalUpdate {
    let known = warning_dismissals(state);
    let (repositories, complete) = RAW_WARNINGS.with(|current| {
        let current = current.borrow();
        let Some(snapshot) = current.as_ref() else {
            return (BTreeMap::new(), false);
        };
        let mut repositories = BTreeMap::new();
        for warning in snapshot.iter() {
            if let (Some((application, _)), Some(repository)) =
                (warning.application_key(), warning.repository())
            {
                if known.contains_key(application) {
                    repositories.insert(application.to_owned(), repository.to_owned());
                }
            }
        }
        (repositories, snapshot.applications_complete())
    });
    warnings::DismissalUpdate {
        known,
        repositories,
        complete,
    }
}

/// Returns active per-app/key dismissals against the full collector snapshot rather than the
/// visible list (which already omitted deleted rows), dropping keys the snapshot no longer carries.
pub(super) fn warning_dismissals(state: &DesktopState) -> warnings::Dismissals {
    let deleted = &persistent_state(state).deleted_warnings;
    let mut dismissals = warnings::Dismissals::new();
    if deleted.is_empty() {
        return dismissals;
    }
    RAW_WARNINGS.with(|current| {
        for warning in current.borrow().iter().flat_map(|snapshot| snapshot.iter()) {
            if let Some((application, key)) = warning.application_key() {
                if deleted.contains(&warning.identity()) {
                    dismissals
                        .entry(application.to_owned())
                        .or_default()
                        .insert(key.to_owned());
                }
            }
        }
    });
    dismissals
}

pub(super) fn current_warnings() -> Arc<Vec<Warning>> {
    WARNINGS.with(|warnings| Arc::clone(&warnings.borrow()))
}

pub(super) fn warning_count() -> usize {
    WARNINGS.with(|warnings| warnings.borrow().len())
}

/// Settles an open warning window only on a completed collector pass so a replacement generation's
/// initial empty collector state does not prematurely discard the previous generation's open
/// window.
pub(super) fn settle_warning_window(
    state: &mut DesktopState,
    outputs: &[ShellOutput],
    ready: bool,
) {
    let Some(window) = generation_state(state).warning_window.filter(|_| ready) else {
        return;
    };
    let warnings = current_warnings();
    let layout = outputs
        .get(window.output)
        .copied()
        .and_then(|output| warning_window_layout(output, &warnings, window.first));
    match layout {
        Some(layout) if layout.first != window.first => {
            update_generation_state(state, |generation| {
                if let Some(window) = generation.warning_window.as_mut() {
                    window.first = layout.first;
                }
            });
        }
        Some(_) => {}
        None => update_generation_state(state, |generation| {
            generation.warning_window = None;
        }),
    }
}

/// Whether the tray differs from the last composition; do not use alone to drive animations (see
/// [`tray_moving`]).
pub(super) fn tray_changed() -> bool {
    TRAY_CHANGED.with(std::cell::Cell::get)
}

/// Whether a tray icon is still animating: host updates and desktop wake timers run on separate
/// clocks, so wakes landing between frames see an unchanged list and would cancel the wake timer
/// and freeze animations after one frame without this.
pub(super) fn tray_moving() -> bool {
    TRAY_MOVING.with(std::cell::Cell::get)
}

pub(super) fn tray_items() -> Rc<Vec<PublishedIcon>> {
    TRAY.with(|tray| Rc::clone(&tray.borrow()))
}

/// Bypass FS mtime granularity so desktop-initiated directory changes appear immediately.
pub(super) fn reread_desktop_directory() {
    DESKTOP.with(|desktop| {
        if let Some(desktop) = desktop.borrow_mut().as_mut() {
            desktop.epoch = desktop.epoch.wrapping_add(1);
            desktop.polled = None;
        }
    });
    refresh_desktop_directory();
}

/// Publish only a completed read and request the next one without doing I/O.
pub(super) fn refresh_desktop_directory() {
    DESKTOP.with(|desktop| {
        if let Some(desktop) = desktop.borrow_mut().as_mut() {
            desktop.poll();
        }
    });
}

/// Reflect a successful desktop operation immediately, before the background
/// confirmation. Older completions can never undo this known result.
pub(super) fn desktop_entry_changed(old: Option<&[u8]>, new: Option<DesktopEntry>) {
    DESKTOP.with(|desktop| {
        if let Some(desktop) = desktop.borrow_mut().as_mut() {
            let available = desktop
                .entries
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    (
                        entry.name.clone(),
                        desktop.available.get(index).copied().unwrap_or(true),
                    )
                })
                .collect::<BTreeMap<_, _>>();
            let changed = new.as_ref().map(|entry| entry.name.clone());
            let entries = Rc::make_mut(&mut desktop.entries);
            if let Some(old) = old {
                entries.retain(|entry| entry.name != old);
            }
            if let Some(new) = new {
                entries.retain(|entry| entry.name != new.name);
                entries.push(new);
            }
            sort_desktop_entries(entries);
            desktop.total = entries.len();
            desktop.available = Rc::new(
                entries
                    .iter()
                    .take(MAX_DESKTOP_TILES)
                    .map(|entry| {
                        changed.as_ref() == Some(&entry.name)
                            || available.get(&entry.name).copied().unwrap_or(true)
                    })
                    .collect(),
            );
            desktop.held.discard_pending();
        }
    });
    reread_desktop_directory();
}

pub(super) fn desktop_unavailable() -> Option<String> {
    DESKTOP.with(|desktop| {
        desktop
            .borrow()
            .as_ref()
            .and_then(|desktop| desktop.unavailable.clone())
    })
}

/// The desktop directory's entries and how many the directory holds in all.
pub(super) fn desktop_listing() -> (Rc<Vec<DesktopEntry>>, usize) {
    DESKTOP.with(|desktop| {
        desktop.borrow().as_ref().map_or_else(
            || (Rc::new(Vec::new()), 0),
            |desktop| (Rc::clone(&desktop.entries), desktop.total),
        )
    })
}

pub(super) fn desktop_availability() -> Rc<Vec<bool>> {
    DESKTOP.with(|desktop| {
        desktop.borrow().as_ref().map_or_else(
            || Rc::new(Vec::new()),
            |desktop| Rc::clone(&desktop.available),
        )
    })
}

pub(super) fn desktop_tile_available(tile: DesktopTile) -> bool {
    tile.entry
        .is_none_or(|index| desktop_availability().get(index).copied().unwrap_or(false))
}

/// All cells the grid can fill, including its gaps and currently empty cells.
pub(super) fn desktop_grid_area(state: &DesktopState) -> Option<(usize, Rect)> {
    let (index, output) = desktop_output(state)?;
    let area = work_area(output);
    let columns = (area.width - DESKTOP_MARGIN * 2 + DESKTOP_TILE_GAP)
        / (DESKTOP_TILE_WIDTH + DESKTOP_TILE_GAP);
    let rows = (area.height - DESKTOP_MARGIN * 2 + DESKTOP_TILE_GAP)
        / (DESKTOP_TILE_HEIGHT + DESKTOP_TILE_GAP);
    if columns <= 0 || rows <= 0 {
        return None;
    }
    let capacity = (columns * rows).min(MAX_DESKTOP_TILES as i32);
    let used_columns = (capacity + rows - 1) / rows;
    let used_rows = rows.min(capacity);
    Some((
        index,
        Rect {
            x: area.x + DESKTOP_MARGIN,
            y: area.y + DESKTOP_MARGIN,
            width: used_columns * (DESKTOP_TILE_WIDTH + DESKTOP_TILE_GAP) - DESKTOP_TILE_GAP,
            height: used_rows * (DESKTOP_TILE_HEIGHT + DESKTOP_TILE_GAP) - DESKTOP_TILE_GAP,
        },
    ))
}

pub(super) fn desktop_grid_pointed_at(state: &DesktopState) -> bool {
    desktop_grid_area(state).is_some_and(|(_, area)| area.contains(state.pointer))
        && InteractionRoute::of(state).pointer() == InteractionOwner::Shell
        && !pointer_on_a_window(state)
        && shell_widget_inspection(state).is_none_or(|inspection| {
            inspection
                .nodes
                .last()
                .is_some_and(|node| node.role == "desktop_item")
        })
}

/// Update protection before consuming a reader result and after input ends it.
pub(super) fn synchronize_desktop_grid(state: &DesktopState) {
    let menu = generation_state(state)
        .desktop_menu
        .as_ref()
        .is_some_and(|menu| {
            desktop_grid_area(state).is_some_and(|(output, area)| {
                menu.output == output && (menu.entry.is_some() || area.contains(menu.at))
            })
        });
    let protected = DESKTOP_RENAME.with(|rename| rename.borrow().is_some())
        || menu
        || desktop_grid_pointed_at(state);
    DESKTOP.with(|desktop| {
        if let Some(desktop) = desktop.borrow_mut().as_mut() {
            if let Some(entries) = desktop.held.pointer(protected) {
                desktop.show(entries);
            }
        }
    });
}

pub(super) fn hold_desktop_grid_press(state: &DesktopState) {
    if desktop_grid_pointed_at(state) {
        DESKTOP.with(|desktop| {
            if let Some(desktop) = desktop.borrow_mut().as_mut() {
                desktop.held.press(());
            }
        });
    }
}

pub(super) fn release_desktop_grid_press(state: &DesktopState) {
    DESKTOP.with(|desktop| {
        if let Some(desktop) = desktop.borrow_mut().as_mut() {
            let _ = desktop.held.release();
        }
    });
    synchronize_desktop_grid(state);
}

pub(super) fn desktop_path(name: Option<&[u8]>) -> Option<PathBuf> {
    DESKTOP.with(|desktop| {
        desktop.borrow().as_ref().map(|desktop| match name {
            Some(name) => desktop.path.join(OsStr::from_bytes(name)),
            None => desktop.path.clone(),
        })
    })
}

pub(super) fn primary_display(state: &DesktopState) -> Option<usize> {
    state
        .displays
        .iter()
        .position(|display| display.primary)
        .or_else(|| (!state.outputs.is_empty()).then_some(0))
}

pub(super) fn desktop_output(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    let index = primary_display(state)?;
    shell_outputs(state)
        .get(index)
        .copied()
        .map(|output| (index, output))
}

/// Runs only on a session's first desktop (`generation_state` is null because no prior generation
/// handed state over), avoiding cursor jumps on reload. Moves the pointer off the broker's initial
/// corner origin to the primary display center.
pub(super) fn place_the_pointer_a_session_starts_with(state: &mut DesktopState) {
    if !state.generation_state.is_null() {
        return;
    }
    if let Some(output) = primary_display(state).and_then(|index| state.outputs.get(index).copied())
    {
        state.pointer = Point {
            x: f64::from(output.x) + f64::from(output.width) / 2.0,
            y: f64::from(output.y) + f64::from(output.height) / 2.0,
        };
    }
    // Write an empty generation_state so an immediate reload won't re-center the pointer.
    update_generation_state(state, |_| {});
}

/// Grid tile storing a listing index (`None` for the overflow tile) instead of cloned entry names,
/// because the grid is re-laid out on every pointer motion event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DesktopTile {
    pub(super) rectangle: Rect,
    /// Which entry of the listing the tile shows, or `None` for the overflow
    /// tile that stands for every entry the grid had no room for.
    pub(super) entry: Option<usize>,
    pub(super) remaining: usize,
}

/// Fills desktop tiles top-to-bottom then left-to-right (keeping icons on the left edge clear of
/// newly opened windows), ending with an overflow tile when entries exceed capacity.
pub(super) fn desktop_grid(
    output: ShellOutput,
    entries: &[DesktopEntry],
    total: usize,
) -> Vec<DesktopTile> {
    let area = work_area(output);
    let columns = (area.width - DESKTOP_MARGIN * 2 + DESKTOP_TILE_GAP)
        / (DESKTOP_TILE_WIDTH + DESKTOP_TILE_GAP);
    let rows = (area.height - DESKTOP_MARGIN * 2 + DESKTOP_TILE_GAP)
        / (DESKTOP_TILE_HEIGHT + DESKTOP_TILE_GAP);
    if columns <= 0 || rows <= 0 {
        return Vec::new();
    }
    let capacity = usize::try_from(columns * rows)
        .expect("a positive tile count fits usize")
        .min(MAX_DESKTOP_TILES);
    let (shown, hidden) = if total <= capacity {
        (entries.len(), 0)
    } else {
        let shown = entries.len().min(capacity - 1);
        (shown, total - shown)
    };
    (0..shown)
        .map(Some)
        .chain((hidden > 0).then_some(None))
        .enumerate()
        .map(|(cell, entry)| {
            let cell = i32::try_from(cell).expect("a bounded cell index fits i32");
            DesktopTile {
                rectangle: Rect {
                    x: area.x
                        + DESKTOP_MARGIN
                        + (cell / rows) * (DESKTOP_TILE_WIDTH + DESKTOP_TILE_GAP),
                    y: area.y
                        + DESKTOP_MARGIN
                        + (cell % rows) * (DESKTOP_TILE_HEIGHT + DESKTOP_TILE_GAP),
                    width: DESKTOP_TILE_WIDTH,
                    height: DESKTOP_TILE_HEIGHT,
                },
                entry,
                remaining: hidden,
            }
        })
        .collect()
}

pub(super) const DESKTOP_ITEM_HIT_TEST: WidgetSite = widget_site!(HitTest);

pub(super) fn desktop_tile_at(state: &DesktopState) -> Option<DesktopTile> {
    let (_, output) = desktop_output(state)?;
    let (entries, total) = desktop_listing();
    desktop_grid(output, &entries, total)
        .into_iter()
        .find(|tile| tile.rectangle.contains(state.pointer))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DesktopTarget {
    /// The entry's name, or empty for the desktop directory itself, which no
    /// entry of it can be named after.
    pub(super) name: Vec<u8>,
    pub(super) directory: bool,
}

pub(super) fn desktop_target(tile: DesktopTile) -> Option<DesktopTarget> {
    if !desktop_tile_available(tile) {
        return None;
    }
    let (entries, _) = desktop_listing();
    match tile.entry {
        Some(index) => entries.get(index).map(|entry| DesktopTarget {
            name: entry.name.clone(),
            directory: entry.directory,
        }),
        // The overflow tile stands for entries the grid had no room for, and
        // the directory holding them is where they are reached.
        None => Some(DesktopTarget {
            name: Vec::new(),
            directory: true,
        }),
    }
}

/// Opens folders in File Explorer and other targets through the system-wide file-type association
/// rather than a desktop-private table.
pub(super) fn open_desktop_target(state: &DesktopState, target: &DesktopTarget) -> DesktopAction {
    let path = desktop_path((!target.name.is_empty()).then_some(target.name.as_slice()));
    let (Some(path), Some((_, output))) = (path, desktop_output(state)) else {
        return DesktopAction::None;
    };
    let path = path.into_os_string().into_vec();
    if target.directory {
        return open_directory_on_output(Path::new(OsStr::from_bytes(&path)), output);
    }
    let parameters = BTreeMap::from([(OPEN_PATH_PARAMETER.to_owned(), path)]);
    // Pre-validate launch parameters because the broker treats invalid launches as a broken
    // generation.
    if !application_spec(FILE_OPENER_APPLICATION_ID)
        .is_some_and(|spec| validate_launch_parameters(&spec, &parameters).is_ok())
    {
        return DesktopAction::None;
    }
    launch_application_with_activation(
        FILE_OPENER_APPLICATION_ID,
        centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
        LaunchSize::Program,
        parameters,
        LaunchActivationTarget::SystemSelectedApplication,
    )
}

pub(super) fn launch_desktop_entry(
    state: &mut DesktopState,
    application: &program::Application,
    output: ShellOutput,
) -> DesktopAction {
    if let Some(action) = super::dynamic_launcher_service::menu(state, application, output) {
        return action;
    }
    if let Some(dbus_name) = application.dbus_name.as_deref() {
        return launch_desktop_dbus(dbus_name, None, output);
    }
    launch_desktop_command_at(
        &application.command,
        application.terminal,
        Some(&application.desktop_id),
        application.directory.as_deref(),
        output,
    )
}

pub(super) fn launch_desktop_entry_action(
    action: &program::ApplicationAction,
    output: ShellOutput,
) -> DesktopAction {
    if let Some(dbus_name) = action.dbus_name.as_deref() {
        return launch_desktop_dbus(dbus_name, Some(&action.identifier), output);
    }
    launch_desktop_command_at(
        &action.command,
        action.terminal,
        Some(&action.desktop_id),
        action.directory.as_deref(),
        output,
    )
}

fn launch_desktop_dbus(
    dbus_name: &str,
    action: Option<&str>,
    output: ShellOutput,
) -> DesktopAction {
    launch_desktop_dbus_with_source(
        dbus_name,
        action,
        None,
        output,
        LaunchActivationSource::Desktop,
    )
}

/// Routes `Activate`, `ActivateAction`, and `Open` (`file:` URI) through one shared registry entry
/// and holder so an already-running single-instance program is reachable by all three.
pub(super) fn launch_desktop_dbus_with_source(
    dbus_name: &str,
    action: Option<&str>,
    open: Option<&str>,
    output: ShellOutput,
    source: LaunchActivationSource,
) -> DesktopAction {
    let mut parameters = BTreeMap::from([(
        DESKTOP_ENTRY_DBUS_NAME_PARAMETER.to_owned(),
        dbus_name.as_bytes().to_vec(),
    )]);
    if let Some(action) = action {
        parameters.insert(
            DESKTOP_ENTRY_DBUS_ACTION_PARAMETER.to_owned(),
            action.as_bytes().to_vec(),
        );
    }
    if let Some(open) = open {
        parameters.insert(
            DESKTOP_ENTRY_DBUS_OPEN_PARAMETER.to_owned(),
            open.as_bytes().to_vec(),
        );
    }
    if !application_spec(DESKTOP_ENTRY_DBUS_APPLICATION_ID)
        .is_some_and(|spec| validate_launch_parameters(&spec, &parameters).is_ok())
    {
        return DesktopAction::None;
    }
    launch_application_with_activation_source(
        DESKTOP_ENTRY_DBUS_APPLICATION_ID,
        centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
        LaunchSize::Program,
        parameters,
        LaunchActivationTarget::ApplicationId {
            app_id: dbus_name.to_owned(),
        },
        source,
    )
}

/// Launches a pinned program's action via `action`; `_program` is intentionally unused and kept
/// only to match the caller's typed menu-target signature.
pub(super) fn launch_program_action(
    _program: &PinnedProgram,
    action: &program::ApplicationAction,
    output: ShellOutput,
) -> DesktopAction {
    launch_desktop_entry_action(action, output)
}

/// Starts one command read from an installed desktop entry. A graphical entry
/// retains the established exactly quoted shell launch; a `Terminal=true`
/// entry goes to SeedTerm as structured argv and is never shell text.
pub(super) fn launch_desktop_command_with_cooperation(
    arguments: &[String],
    terminal: bool,
    activation_app_id: Option<&str>,
    output: ShellOutput,
    disabled: bool,
) -> DesktopAction {
    let action = launch_desktop_command_at(arguments, terminal, activation_app_id, None, output);
    if disabled {
        cooperation::disable_launch(action)
    } else {
        action
    }
}

fn launch_desktop_command_at(
    arguments: &[String],
    terminal: bool,
    activation_app_id: Option<&str>,
    directory: Option<&Path>,
    output: ShellOutput,
) -> DesktopAction {
    let arguments = arguments
        .iter()
        .map(|argument| argument.as_bytes().to_vec())
        .collect::<Vec<_>>();
    launch_desktop_command_with_source(
        &arguments,
        terminal,
        activation_app_id,
        directory,
        output,
        LaunchActivationSource::Desktop,
    )
}

/// Accepts `&[Vec<u8>]` because Linux file names are arbitrary byte strings rather than guaranteed
/// UTF-8; SeedTerm's JSON command vector fails closed on non-UTF-8 arguments instead of altering
/// them.
pub(super) fn desktop_command_parameters(
    arguments: &[Vec<u8>],
    directory: Option<&Path>,
) -> Option<BTreeMap<String, Vec<u8>>> {
    if arguments.is_empty()
        || arguments.iter().any(|argument| argument.contains(&0))
        || directory.is_some_and(|path| {
            !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0)
        })
    {
        return None;
    }
    // `exec` so the shell is replaced by the program rather than waiting
    // beside it: what the session then holds is the program itself, which is
    // what the window it opens belongs to.
    let mut command = Vec::new();
    if let Some(directory) = directory {
        command.extend_from_slice(b"cd -- ");
        command.extend_from_slice(&shell_quoted_bytes(
            directory.as_os_str().as_encoded_bytes(),
        ));
        command.extend_from_slice(b" && ");
    }
    command.extend_from_slice(b"exec ");
    for (index, argument) in arguments.iter().enumerate() {
        if index > 0 {
            command.push(b' ');
        }
        command.extend_from_slice(&shell_quoted_bytes(argument));
    }
    Some(BTreeMap::from([(
        DESKTOP_ENTRY_COMMAND_PARAMETER.to_owned(),
        command,
    )]))
}

pub(super) fn launch_desktop_command_with_source(
    arguments: &[Vec<u8>],
    terminal: bool,
    activation_app_id: Option<&str>,
    directory: Option<&Path>,
    output: ShellOutput,
    source: LaunchActivationSource,
) -> DesktopAction {
    if directory
        .is_some_and(|path| !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0))
    {
        return DesktopAction::None;
    }
    if terminal {
        let preferred = preferred_terminals();
        let Some(chosen) = chosen_terminal(&preferred, TerminalNeed::Command) else {
            return DesktopAction::None;
        };
        let directory =
            directory.map_or(b"".as_slice(), |path| path.as_os_str().as_encoded_bytes());
        let Ok(mut launch) = run_in_terminal(&chosen, arguments, directory, output, source, None)
        else {
            return DesktopAction::None;
        };
        if let (
            Some(id),
            DesktopAction::LaunchApplication {
                service_context, ..
            },
        ) = (activation_app_id, &mut launch)
        {
            service_context.insert("desktop_application".to_owned(), id.to_owned());
        }
        return launch;
    }
    let Some(parameters) = desktop_command_parameters(arguments, directory) else {
        return DesktopAction::None;
    };
    // Pre-validate parameters against the registry spec: the broker treats an invalid or
    // over-length launch as a broken generation and brings down the desktop session.
    if !application_spec(DESKTOP_ENTRY_APPLICATION_ID)
        .is_some_and(|spec| validate_launch_parameters(&spec, &parameters).is_ok())
    {
        return DesktopAction::None;
    }
    launch_application_with_activation_source(
        DESKTOP_ENTRY_APPLICATION_ID,
        centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
        LaunchSize::Program,
        parameters,
        activation_app_id.map_or(LaunchActivationTarget::RegisteredApplication, |app_id| {
            LaunchActivationTarget::ApplicationId {
                app_id: app_id.to_owned(),
            }
        }),
        source,
    )
}

/// Launches a terminal command as a JSON-encoded argv vector; the receiving app decodes it and
/// passes elements directly to `execve` on a PTY.
pub(super) fn launch_catalog_command_with_source(
    application: &CatalogApplication,
    arguments: &[String],
    directory: &[u8],
    output: ShellOutput,
    source: LaunchActivationSource,
    purpose: Option<&str>,
) -> DesktopAction {
    if !application.command_argv {
        return DesktopAction::None;
    }
    let Ok(encoded) = serde_json::to_vec(arguments) else {
        return DesktopAction::None;
    };
    let mut parameters =
        BTreeMap::from([(REPOSITORY_APP_COMMAND_ARGV_PARAMETER.to_owned(), encoded)]);
    if application.open_path && !directory.is_empty() {
        parameters.insert(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            directory.to_vec(),
        );
    }
    if let Some(purpose) = purpose {
        parameters.insert(
            LAUNCH_PURPOSE_PARAMETER.to_owned(),
            purpose.as_bytes().to_vec(),
        );
    }
    let spec = repository_program_spec(application);
    if validate_launch_parameters(&spec, &parameters).is_err() {
        return DesktopAction::None;
    }
    launch_application_with_activation_source(
        &application.id,
        centered_in_work_area(output, application.width, application.height),
        LaunchSize::Desktop,
        parameters,
        LaunchActivationTarget::RegisteredApplication,
        source,
    )
}

/// Single-quotes an argument (`'` escaped as `'\''`) so nothing inside is shell-special and the
/// exact desktop-entry bytes reach the program.
#[cfg(test)]
pub(super) fn shell_quoted(argument: &str) -> String {
    String::from_utf8(shell_quoted_bytes(argument.as_bytes())).expect("quoting keeps text text")
}

/// The quoting itself, on an argument that is bytes rather than text, which a
/// file name is. The quoting is byte-exact for the same reason: a shell reads
/// single quotes byte by byte, so what the program receives is these bytes.
pub(super) fn shell_quoted_bytes(argument: &[u8]) -> Vec<u8> {
    let mut quoted = Vec::with_capacity(argument.len() + 2);
    quoted.push(b'\'');
    for byte in argument {
        if *byte == b'\'' {
            quoted.extend_from_slice(b"'\\''");
        } else {
            quoted.push(*byte);
        }
    }
    quoted.push(b'\'');
    quoted
}

pub(super) fn launch_registered_application(
    application_id: &str,
    rectangle: Rect,
) -> DesktopAction {
    let parameters = BTreeMap::new();
    if !application_spec(application_id)
        .is_some_and(|spec| validate_launch_parameters(&spec, &parameters).is_ok())
    {
        return DesktopAction::None;
    }
    launch_application(application_id, rectangle, LaunchSize::Desktop, parameters)
}

pub(super) fn launch_registered_application_from_service(
    application_id: &str,
    rectangle: Rect,
    request: u64,
) -> DesktopAction {
    let parameters = BTreeMap::new();
    if !application_spec(application_id)
        .is_some_and(|spec| validate_launch_parameters(&spec, &parameters).is_ok())
    {
        return DesktopAction::None;
    }
    launch_application_from_service(
        application_id,
        rectangle,
        LaunchSize::Desktop,
        parameters,
        request,
    )
}

pub(super) fn launch_catalog_application(
    application: &CatalogApplication,
    output: ShellOutput,
) -> DesktopAction {
    launch_application(
        &application.id,
        centered_in_work_area(output, application.width, application.height),
        LaunchSize::Desktop,
        BTreeMap::new(),
    )
}

/// Launches a catalog app beneath the pointer (not screen center) to match keyboard launches on the
/// active display; missing apps or off-screen pointers do nothing while consuming the shortcut.
pub(super) fn launch_catalog_under_pointer(
    state: &DesktopState,
    application_id: &str,
) -> DesktopAction {
    let applications = catalog_applications();
    let Some(application) = applications
        .iter()
        .find(|application| application.id == application_id)
    else {
        return DesktopAction::None;
    };
    application_placement(
        state.pointer,
        &sized_outputs(state),
        application.width,
        application.height,
    )
    .map_or(DesktopAction::None, |rectangle| {
        launch_application(
            &application.id,
            rectangle,
            LaunchSize::Desktop,
            BTreeMap::new(),
        )
    })
}

/// Super+Q shortcut always opens SeedTerm directly, ignoring `xdg-terminals.list` (which only
/// governs `Terminal=true` desktop entries).
pub(super) fn launch_seedterm(state: &DesktopState) -> DesktopAction {
    launch_catalog_under_pointer(state, SEEDTERM_APPLICATION_ID)
}

pub(super) fn launch_task_manager(state: &DesktopState) -> DesktopAction {
    launch_catalog_under_pointer(state, TASK_MANAGER_APPLICATION_ID)
}

/// Open the exact requested directory through File Explorer's declared path
/// slot. No filesystem work runs on this thread; Explorer owns opening it.
pub(super) fn open_directory_in_file_explorer(state: &DesktopState, path: &Path) -> DesktopAction {
    let Some((_, output)) = pointer_or_first_output(state) else {
        return DesktopAction::None;
    };
    open_directory_on_output(path, output)
}

fn open_directory_on_output(path: &Path, output: ShellOutput) -> DesktopAction {
    open_path_on_output(FILE_EXPLORER_APPLICATION_ID, path, output)
}

pub(super) fn open_path_in_application(
    state: &DesktopState,
    application_id: &str,
    path: &Path,
) -> DesktopAction {
    let Some((_, output)) = pointer_or_first_output(state) else {
        return DesktopAction::None;
    };
    open_path_on_output(application_id, path, output)
}

fn open_path_on_output(application_id: &str, path: &Path, output: ShellOutput) -> DesktopAction {
    let applications = catalog_applications();
    let Some(application) = applications
        .iter()
        .find(|application| application.id == application_id && application.open_path)
    else {
        return DesktopAction::None;
    };
    let parameters = BTreeMap::from([(
        REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
        path.as_os_str().as_bytes().to_vec(),
    )]);
    let spec = repository_program_spec(application);
    if validate_launch_parameters(&spec, &parameters).is_err() {
        return DesktopAction::None;
    }
    launch_application(
        &application.id,
        centered_in_work_area(output, application.width, application.height),
        LaunchSize::Desktop,
        parameters,
    )
}

pub(super) fn launch_file_explorer(state: &DesktopState) -> DesktopAction {
    launch_catalog_under_pointer(state, FILE_EXPLORER_APPLICATION_ID)
}

/// Funnel for all app launches: also notifies the tray host to scan immediately for a new session
/// bus instead of waiting for idle polling.
pub(super) fn launch_application(
    application_id: &str,
    rectangle: Rect,
    size: LaunchSize,
    parameters: BTreeMap<String, Vec<u8>>,
) -> DesktopAction {
    launch_application_with_activation(
        application_id,
        rectangle,
        size,
        parameters,
        LaunchActivationTarget::RegisteredApplication,
    )
}

pub(super) fn launch_application_with_activation(
    application_id: &str,
    rectangle: Rect,
    size: LaunchSize,
    parameters: BTreeMap<String, Vec<u8>>,
    activation_target: LaunchActivationTarget,
) -> DesktopAction {
    launch_application_with_activation_source(
        application_id,
        rectangle,
        size,
        parameters,
        activation_target,
        LaunchActivationSource::Desktop,
    )
}

/// Starts an application on behalf of one still-pending authenticated desktop
/// service call. The broker, not this generation, decides whether that caller
/// has fresh physical input worth turning into a one-use token.
pub(super) fn launch_application_from_service(
    application_id: &str,
    rectangle: Rect,
    size: LaunchSize,
    parameters: BTreeMap<String, Vec<u8>>,
    request: u64,
) -> DesktopAction {
    launch_application_with_activation_source(
        application_id,
        rectangle,
        size,
        parameters,
        LaunchActivationTarget::RegisteredApplication,
        LaunchActivationSource::DesktopServiceRequest { request },
    )
}

pub(super) fn launch_application_with_activation_source(
    application_id: &str,
    rectangle: Rect,
    size: LaunchSize,
    parameters: BTreeMap<String, Vec<u8>>,
    activation_target: LaunchActivationTarget,
    activation_source: LaunchActivationSource,
) -> DesktopAction {
    let mut parameters = parameters;
    add_locale_launch_parameters(&mut parameters);
    tray::expect_launch();
    let mut service_context = match &activation_target {
        LaunchActivationTarget::ApplicationId { app_id }
            if matches!(
                application_id,
                DESKTOP_ENTRY_APPLICATION_ID
                    | DESKTOP_ENTRY_DBUS_APPLICATION_ID
                    | DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID
            ) =>
        {
            BTreeMap::from([("desktop_application".to_owned(), app_id.clone())])
        }
        _ => BTreeMap::new(),
    };
    // Selection was prepared by the catalog worker. Input handling only clones
    // it; the launch worker independently pins/hashes the actual native image.
    let image_declaration = service_context
        .get("desktop_application")
        .and_then(|id| program::cached_entry_source(id))
        .and_then(|selected| selected.declaration_for_launch().cloned())
        .or_else(|| {
            use super::notification_policy::{notification_source_kind, NotificationSourceKind};
            use seeddesk_core::launch_image::{ExpectedImage, LaunchImageDeclaration};

            if notification_source_kind(application_id) != NotificationSourceKind::Registered {
                return None;
            }
            let applications = catalog_applications();
            let application = applications
                .iter()
                .find(|entry| entry.id == application_id)?;
            let spec = repository_program_spec(application);
            // Only filters current catalog membership (`Bundled` source); the broker still resolves
            // the accepted payload and authenticates the caller later.
            if !matches!(spec.source, ApplicationSource::Bundled { .. }) {
                return None;
            }
            // Logical source slot only; grants no image authority and prevents id-reuse from
            // adopting prior authority.
            let slot = crate::dynamic_launcher::admission::registered_installation_key(
                &spec,
                application.repository.as_deref(),
            )
            .ok()?;
            service_context.insert(
                crate::dynamic_launcher::admission::SOURCE_CONTEXT.into(),
                slot,
            );
            Some(LaunchImageDeclaration {
                source_key: format!("catalog:{}", spec.id),
                expected: ExpectedImage::Registered {
                    application_id: spec.id,
                    revision: None,
                },
            })
        });
    DesktopAction::LaunchApplication {
        image_declaration,
        required_executable: None,
        service_context,
        application_id: application_id.to_owned(),
        rectangle,
        launch_context: 0,
        size,
        parameters,
        kept_open_paths: Vec::new(),
        activation_target,
        activation_source,
        clipboard_without_focus: false,
        desktop_tools: false,
    }
}

#[cfg(test)]
#[path = "portal_notification_launch_tests.rs"]
mod notification_launch_tests;

pub(super) fn application_spec(application_id: &str) -> Option<ApplicationSpec> {
    generation_manifest(desktop_policy())
        .applications
        .into_iter()
        .find(|spec| spec.id == application_id)
}

pub(super) struct SettingsLayout {
    pub(super) panel: Rect,
    pub(super) title: Rect,
    pub(super) preview: Rect,
    pub(super) primary: Rect,
    pub(super) enabled: Rect,
    pub(super) display_primary: Rect,
    pub(super) display_status: Rect,
    /// The whole row the display page splits between the bar and variable
    /// refresh checkboxes; the color and power pages use it whole.
    pub(super) menu_bar: Rect,
    pub(super) display_bar: Rect,
    pub(super) adaptive_sync: Rect,
    pub(super) bar_edge: Rect,
    pub(super) selected: Rect,
    pub(super) arrangement: Rect,
    pub(super) resolution: Rect,
    pub(super) orientation: Rect,
    pub(super) refresh: Rect,
    pub(super) scale: Rect,
    pub(super) lock_after: Rect,
    pub(super) inhibit_status: Rect,
    /// The way to the same page in Settings, where the display has room for one more row.
    pub(super) open_settings: Option<Rect>,
    pub(super) apply: Rect,
    pub(super) close: Rect,
}

const SETTINGS_ROWS: i32 = 11;

/// The least width the panel's rows can be read and worked at. It describes
/// room for scaled content, like the preferred width: a fixed floor would
/// reject the entire panel at 75% text size.
pub(super) fn settings_min_width() -> i32 {
    seeddesk_ui::appearance::metric(420)
}

pub(super) fn settings_chrome_height() -> i32 {
    let s = shell_spacing();
    let row_gap = shell_px(s.settings_row_gap);
    shell_px(s.settings_padding) * 2
        + shell_px(s.settings_title_height)
        + row_gap
        + row_gap * 2
        + shell_px(s.settings_row_height) * SETTINGS_ROWS
        + row_gap * (SETTINGS_ROWS + 1)
        + shell_px(s.settings_button_height)
}

/// Returns `None` only when the output lacks room; displays below the protocol's scaling floor are
/// unscaled, so render scaling can never make the settings panel unreachable.
pub(super) fn settings_layout(output: ShellOutput) -> Option<SettingsLayout> {
    settings_layout_at(output, true)
}

/// Whether the display settings panel fits on `output`'s bar at all, wherever along it the theme
/// opens it. What the bar's status section is laid out by, before any section is moved.
pub(super) fn settings_fit(output: ShellOutput) -> bool {
    settings_layout_at(output, false).is_some()
}

/// The panel lined up with the status section where the theme puts it (`placed`), or where
/// Original's order of the bar does.
fn settings_layout_at(output: ShellOutput, placed: bool) -> Option<SettingsLayout> {
    if !output.shows_bar() {
        return None;
    }
    let s = shell_spacing();
    let title_height = shell_px(s.settings_title_height);
    let button_width = shell_px(s.settings_button_width);
    let button_height = shell_px(s.settings_button_height);
    let preview_base = shell_px(s.settings_preview_height);
    let clock = shell_px(s.clock_margin);
    let area = clear_of_bar(output);
    let bar = bar_rect(output);
    let width = shell_px(s.settings_width).min(area.width - clock * 2);
    let compact = settings_chrome_height() + preview_base > area.height;
    let gap = if compact {
        3
    } else {
        shell_px(s.settings_row_gap)
    };
    let row_height = if compact {
        26
    } else {
        shell_px(s.settings_row_height)
    };
    let preview_height = if compact { 44 } else { preview_base };
    let padding = if compact {
        8
    } else {
        shell_px(s.settings_padding)
    };
    let height = padding * 2
        + title_height
        + preview_height
        + row_height * SETTINGS_ROWS
        + gap * (SETTINGS_ROWS + 4)
        + button_height;
    if width < settings_min_width() || height > area.height {
        return None;
    }
    let link_height = row_height + gap;
    let linked = !compact && height + link_height <= area.height;
    let height = height + i32::from(linked) * link_height;
    let along = if placed {
        section_panel_along(output, BarSection::Status, clock)
    } else {
        PanelAlong::End(output.edge.end(bar) - clock)
    };
    let panel = panel_on_bar(output, width, height, along);
    let left = panel.x + padding;
    let content_width = panel.width - padding * 2;
    let row = |y: i32, height: i32| Rect {
        x: left,
        y,
        width: content_width,
        height,
    };
    let title = row(panel.y + padding, title_height);
    let preview = row(title.bottom() + gap, preview_height);
    let selected = row(preview.bottom() + gap * 2, row_height);
    let arrangement = row(selected.bottom() + gap, row_height);
    let primary = row(arrangement.bottom() + gap, row_height);
    let menu_bar = row(primary.bottom() + gap, row_height);
    let bar_edge = row(menu_bar.bottom() + gap, row_height);
    let resolution = row(bar_edge.bottom() + gap, row_height);
    let orientation = row(resolution.bottom() + gap, row_height);
    let refresh = row(orientation.bottom() + gap, row_height);
    let scale = row(refresh.bottom() + gap, row_height);
    let lock_after = row(scale.bottom() + gap, row_height);
    let inhibit_status = row(lock_after.bottom() + gap, row_height);
    let open_settings = linked.then(|| row(inhibit_status.bottom() + gap, row_height));
    let buttons_y = open_settings.unwrap_or(inhibit_status).bottom() + gap * 2;
    let close = Rect {
        x: panel.right() - padding - button_width,
        y: buttons_y,
        width: button_width,
        height: button_height,
    };
    let apply = Rect {
        x: close.x - gap - button_width,
        ..close
    };
    // Display checkboxes share their existing row; Color still uses the full
    // primary rectangle for its temperature stepper.
    let enabled = Rect {
        width: (primary.width - gap) / 2,
        ..primary
    };
    let display_primary = Rect {
        x: enabled.right() + gap,
        width: primary.right() - enabled.right() - gap,
        ..primary
    };
    let display_status = Rect {
        x: left,
        width: apply.x - left - gap,
        ..apply
    };
    let display_bar = Rect {
        width: (menu_bar.width - gap) / 2,
        ..menu_bar
    };
    let adaptive_sync = Rect {
        x: display_bar.right() + gap,
        width: menu_bar.right() - display_bar.right() - gap,
        ..menu_bar
    };
    Some(SettingsLayout {
        panel,
        title,
        preview,
        primary,
        enabled,
        display_primary,
        display_status,
        menu_bar,
        display_bar,
        adaptive_sync,
        bar_edge,
        selected,
        arrangement,
        resolution,
        orientation,
        refresh,
        scale,
        lock_after,
        inhibit_status,
        open_settings,
        apply,
        close,
    })
}

/// A stepper row's decrement box, value box, and increment box, laid out
/// right to left against the row's right edge.
pub(super) fn stepper_boxes(row: Rect) -> (Rect, Rect, Rect) {
    let s = shell_spacing();
    let stepper = shell_px(s.settings_stepper_width);
    let value_width = shell_px(s.settings_value_width);
    let increment = Rect {
        x: row.right() - stepper,
        y: row.y,
        width: stepper,
        height: row.height,
    };
    let value = Rect {
        x: increment.x - value_width,
        width: value_width,
        ..increment
    };
    let decrement = Rect {
        x: value.x - stepper,
        width: stepper,
        ..increment
    };
    (decrement, value, increment)
}

pub(super) fn row_checkbox(row: Rect) -> Rect {
    Rect {
        x: row.right() - SETTINGS_CHECKBOX,
        y: row.y + (row.height - SETTINGS_CHECKBOX) / 2,
        width: SETTINGS_CHECKBOX,
        height: SETTINGS_CHECKBOX,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WarningRowLayout {
    pub(super) rectangle: Rect,
    /// Application icon box, or `None` for system-level warnings (such as pending upgrades), whose
    /// text starts without icon indentation.
    pub(super) icon: Option<Rect>,
    /// Deletes this row from the desktop even while its source continues to
    /// publish it.
    pub(super) close: Rect,
    pub(super) title: Rect,
    pub(super) detail: Rect,
    pub(super) warning: usize,
}

pub(super) struct WarningWindowLayout {
    pub(super) panel: Rect,
    pub(super) title: Rect,
    pub(super) rows: Vec<WarningRowLayout>,
    pub(super) scrollbar: Option<(Rect, Rect)>,
    pub(super) first: usize,
    pub(super) shown: usize,
}

#[cfg(test)]
pub(super) fn warning_tray_item_rect(output: ShellOutput) -> Option<Rect> {
    warning_tray_item_rect_in(output, bar_layout())
}

fn warning_tray_item_rect_in(output: ShellOutput, layout: BarLayout) -> Option<Rect> {
    let tray = bar_status_in(output, layout).tray?;
    built_in_tray_items()
        .iter()
        .position(|item| *item == TrayItem::Warnings)
        .map(|index| tray_item_rect(output.edge, tray, index))
}

/// Available width for a warning row's title and detail; shared by height measurement and text
/// layout so measured height matches wrapped lines.
fn warning_row_text_width(row_width: i32, warning: &Warning) -> i32 {
    let gap = warning_window_row_text_gap();
    let icon = if warning.application.is_some() {
        WARNING_WINDOW_ROW_ICON_SIZE + gap
    } else {
        0
    };
    let close = if warning.is_saved_settings() || warning.is_background_work_unavailable() {
        0
    } else {
        WARNING_WINDOW_ROW_CLOSE_SIZE
    };
    (row_width - shell_metric(|s| s.warning_window_row_mark_width) - gap - icon - close - gap)
        .max(0)
}

fn warning_row_lines(font: ShellFont, text: &str, width: i32) -> usize {
    wrapped_words(font, text, width, usize::MAX).len().max(1)
}

/// Takes an explicit `warnings` snapshot so geometry, drawing, and press hit-testing agree on the
/// same list and indices.
pub(super) fn warning_window_layout(
    output: ShellOutput,
    warnings: &[Warning],
    requested_first: usize,
) -> Option<WarningWindowLayout> {
    let total = warnings.len();
    if total == 0 || !output.shows_bar() {
        return None;
    }
    // The panel stands at the end of the bar the theme puts the status section at, so the theme's
    // order of the bar is taken before everything else is measured in SeedDesk's appearance.
    let order = bar_layout();
    // Enter trusted surface style so layout, drawing, inspection, and hit-testing measure text
    // identically.
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let anchor = warning_tray_item_rect_in(output, order)?;
    let s = shell_spacing();
    let padding = shell_px(s.warning_window_padding);
    let title_height = shell_px(s.warning_window_title_height);
    let title_gap = shell_px(s.warning_window_title_gap);
    let row_mark_width = shell_px(s.warning_window_row_mark_width);
    let row_text_gap = shell_px(s.warning_window_row_text_gap);
    let row_height = shell_px(s.warning_window_row_height);
    let scrollbar = shell_px(s.start_scrollbar_width) + shell_px(s.start_scrollbar_gap);
    let area = clear_of_bar(output);
    let available_width = area.width.saturating_sub(shell_px(s.clock_margin) * 2);
    let width = shell_px(s.warning_window_width).min(available_width);
    if width < shell_px(s.warning_window_min_width) {
        return None;
    }
    let chrome = padding * 2 + title_height + title_gap;
    let room = area.height.saturating_sub(chrome);
    // Wrap every row without truncation, and reserve scrollbar width whenever `total > 1` so
    // neighbouring rows scrolling the list never narrow text.
    let measured_row_width = width - padding * 2 - if total > 1 { scrollbar } else { 0 };
    let heights = warnings
        .iter()
        .map(|warning| {
            let text_width = warning_row_text_width(measured_row_width, warning);
            let title = warning_row_lines(body_font(), &warning.title, text_width);
            let detail = warning_row_lines(detail_font(), &warning.detail, text_width);
            (10 + title as i32 * body_font().line_height
                + 5
                + detail as i32 * detail_font().line_height)
                .max(row_height)
        })
        .collect::<Vec<_>>();
    let (first, shown, rows_height) = {
        let mut first = requested_first.min(total - 1);
        let mut shown = 0;
        let mut height = 0;
        for &next in heights.iter().skip(first).take(WARNING_WINDOW_MAX_ROWS) {
            if height + next > room {
                break;
            }
            height += next;
            shown += 1;
        }
        if first + shown == total {
            while first > 0
                && shown < WARNING_WINDOW_MAX_ROWS
                && height + heights[first - 1] <= room
            {
                first -= 1;
                shown += 1;
                height += heights[first];
            }
        }
        (first, shown, height)
    };
    if shown == 0 {
        return None;
    }
    let height = chrome + rows_height;
    let panel = panel_on_bar(
        output,
        width,
        height,
        PanelAlong::End(output.edge.end(anchor)),
    );
    let title = Rect {
        x: panel.x + padding,
        y: panel.y + padding,
        width: panel.width - padding * 2,
        height: title_height,
    };
    let list = Rect {
        x: title.x,
        y: title.bottom() + title_gap,
        width: title.width,
        height: rows_height,
    };
    let scrolls = total > shown;
    let row_width = if scrolls {
        list.width - scrollbar
    } else {
        list.width
    };
    let mut row_y = list.y;
    let rows = (first..total)
        .take(shown)
        .map(|warning| {
            let rectangle = Rect {
                x: list.x,
                y: row_y,
                width: row_width,
                height: heights[warning],
            };
            row_y = rectangle.bottom();
            let marked_x = rectangle.x + row_mark_width + row_text_gap;
            let icon = warnings
                .get(warning)
                .and_then(|warning| warning.application.as_ref())
                .map(|_| Rect {
                    x: marked_x,
                    y: rectangle.y + (rectangle.height - WARNING_WINDOW_ROW_ICON_SIZE) / 2,
                    width: WARNING_WINDOW_ROW_ICON_SIZE,
                    height: WARNING_WINDOW_ROW_ICON_SIZE,
                });
            let text_x = icon.map_or(marked_x, |square| {
                square.right() + warning_window_row_text_gap()
            });
            let mut close = Rect {
                x: rectangle.right() - WARNING_WINDOW_ROW_CLOSE_SIZE,
                y: rectangle.y + (rectangle.height - WARNING_WINDOW_ROW_CLOSE_SIZE) / 2,
                width: WARNING_WINDOW_ROW_CLOSE_SIZE,
                height: WARNING_WINDOW_ROW_CLOSE_SIZE,
            };
            if warnings[warning].is_saved_settings()
                || warnings[warning].is_background_work_unavailable()
            {
                close = Rect {
                    x: rectangle.right(),
                    y: rectangle.y,
                    width: 0,
                    height: 0,
                };
            }
            let text_right = close.x - warning_window_row_text_gap();
            let title_height =
                warning_row_lines(body_font(), &warnings[warning].title, text_right - text_x)
                    as i32
                    * body_font().line_height;
            let detail_height = warning_row_lines(
                detail_font(),
                &warnings[warning].detail,
                text_right - text_x,
            ) as i32
                * detail_font().line_height;
            WarningRowLayout {
                rectangle,
                icon,
                close,
                title: Rect {
                    x: text_x,
                    y: rectangle.y + 5,
                    width: (text_right - text_x).max(0),
                    height: title_height,
                },
                detail: Rect {
                    x: text_x,
                    y: rectangle.bottom() - 5 - detail_height,
                    width: (text_right - text_x).max(0),
                    height: detail_height,
                },
                warning,
            }
        })
        .collect::<Vec<_>>();
    let scrollbar = scrolls.then(|| {
        let track = Rect {
            x: list.right() - start_scrollbar_width(),
            y: list.y,
            width: start_scrollbar_width(),
            height: list.height,
        };
        let total = i64::try_from(total).expect("a bounded warning count fits i64");
        let visible = i64::try_from(shown).expect("a visible warning count fits i64");
        let height = (i64::from(track.height) * visible / total.max(1))
            .try_into()
            .unwrap_or(track.height)
            .clamp(START_SCROLLBAR_MIN_THUMB.min(track.height), track.height);
        let travel = i64::from(track.height - height);
        let offset = (travel * i64::try_from(first).expect("a first warning index fits i64")
            / (total - visible).max(1))
        .try_into()
        .unwrap_or(0);
        let thumb = Rect {
            y: track.y + offset,
            height,
            ..track
        };
        (track, thumb)
    });
    Some(WarningWindowLayout {
        panel,
        title,
        rows,
        scrollbar,
        first,
        shown,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WarningControl {
    Row(warnings::WarningIdentity),
    Scroll,
}

pub(super) fn warning_controls_blocked(point: Point) -> bool {
    WARNING_CONTROLS.with(|guard| {
        guard
            .borrow()
            .blocked_at(seeddesk_core::clock::behaviour(), |rect| {
                rect.contains(point)
            })
    })
}

pub(super) fn inactive_warning_controls() -> Vec<Rect> {
    WARNING_CONTROLS.with(|guard| {
        guard
            .borrow()
            .inactive_rects(seeddesk_core::clock::behaviour())
            .copied()
            .collect()
    })
}

pub(super) fn schedule_warning_controls(state: &mut DesktopState) {
    let _ = open_warning_window(state);
    if let Some(deadline) = WARNING_CONTROLS.with(|guard| guard.borrow().next_deadline()) {
        let remaining = deadline.saturating_duration_since(seeddesk_core::clock::behaviour());
        request_wake(
            state,
            u64::try_from(remaining.as_micros())
                .unwrap_or(u64::MAX)
                .max(MIN_DESKTOP_WAKE_MICROS),
        );
    }
}

pub(super) fn open_warning_window(state: &DesktopState) -> Option<(usize, WarningWindowLayout)> {
    let Some(window) = generation_state(state).warning_window else {
        WARNING_CONTROLS.with(|guard| guard.borrow_mut().reset());
        return None;
    };
    let output = shell_outputs(state).get(window.output).copied()?;
    let warnings = current_warnings();
    let layout = warning_window_layout(output, &warnings, window.first)?;
    let mut targets = layout
        .rows
        .iter()
        .filter_map(|row| {
            warnings
                .get(row.warning)
                .map(|warning| (WarningControl::Row(warning.identity()), row.rectangle))
        })
        .collect::<Vec<_>>();
    targets.extend(
        layout
            .scrollbar
            .map(|(rect, _)| (WarningControl::Scroll, rect)),
    );
    WARNING_CONTROLS.with(|guard| {
        let now = seeddesk_core::clock::behaviour();
        let mut guard = guard.borrow_mut();
        guard.expire(now);
        let persistent_key = warnings
            .iter()
            .filter(|warning| {
                warning.is_saved_settings() || warning.is_background_work_unavailable()
            })
            .map(|warning| format!("{}:{}", warning.title, warning.detail))
            .collect::<Vec<_>>();
        let persistent_key = (!persistent_key.is_empty()).then(|| persistent_key.join("\n"));
        guard.observe(persistent_key, targets, now);
    });
    Some((window.output, layout))
}

/// Controls row hover highlight and widget-inspector interactivity; must stay in sync with
/// `handle_warning_window_press`.
pub(super) fn warning_row_answers_press(
    warning: &Warning,
    applications: &[CatalogApplication],
) -> bool {
    let catalogued = |id: &str| applications.iter().any(|application| application.id == id);
    warning.is_saved_settings()
        || warning.is_background_work_unavailable()
        || warning.dismiss_on_press
        || warning.dependency_update_key().is_some()
        || warning.official_update_key().is_some()
        || warning.rust_toolchain_upgrade().is_some()
        || ((warning.is_package_upgrade()
            || warning.server_package_upgrade().is_some()
            || warning.official_fast_forward().is_some())
            && catalogued(SEEDTERM_APPLICATION_ID))
        || warning.application.as_deref().is_some_and(catalogued)
}

/// Opens SeedTerm with a generation-owned command queued for its startup exchange to claim as
/// editable text (never auto-submitted), and closes the warning window.
fn open_terminal_command(
    state: &mut DesktopState,
    output: ShellOutput,
    command: TerminalCommand,
) -> DesktopAction {
    let applications = catalog_applications();
    let Some(seedterm) = applications
        .iter()
        .find(|application| application.id == SEEDTERM_APPLICATION_ID)
    else {
        return DesktopAction::None;
    };
    update_generation_state(state, |generation| {
        generation.warning_window = None;
        generation.pending_terminal_command = Some(command);
    });
    launch_catalog_application(seedterm, output)
}

/// Dispatches warning-window presses (must stay in sync with `warning_row_answers_press`);
/// unhandled clicks inside the panel are consumed rather than dismissed so input never falls
/// through to surfaces underneath.
pub(super) fn handle_warning_window_press(
    state: &mut DesktopState,
    output: usize,
    layout: &WarningWindowLayout,
    button: u32,
) -> DesktopAction {
    if button != PRIMARY_POINTER_BUTTON || warning_controls_blocked(state.pointer) {
        return DesktopAction::None;
    }
    let page = i64::try_from(layout.shown).unwrap_or(1);
    let mut paged = None;
    if press_row_scrollbar(
        RowScrollView::WarningWindow,
        layout.scrollbar,
        state.pointer,
        button,
        |direction| paged = Some(direction * page),
    ) {
        if let Some(rows) = paged {
            scroll_warning_window_by(state, layout, rows);
        }
        return DesktopAction::None;
    }
    let Some(output) = shell_outputs(state).get(output).copied() else {
        return DesktopAction::None;
    };
    let warnings = current_warnings();
    if let Some(warning_index) = layout
        .rows
        .iter()
        .find(|row| {
            row.close.contains(state.pointer)
                || (row.rectangle.contains(state.pointer)
                    && warnings
                        .get(row.warning)
                        .is_some_and(|warning| warning.dismiss_on_press))
        })
        .map(|row| row.warning)
    {
        let Some(identity) = warnings.get(warning_index).map(Warning::identity) else {
            return DesktopAction::None;
        };
        drop(warnings);
        update_persistent_state(state, |persistent| {
            persistent.deleted_warnings.insert(identity.clone());
        });
        WARNINGS.with(|warnings| {
            let mut warnings = warnings.borrow_mut();
            if warning_index < warnings.len() {
                Arc::make_mut(&mut warnings).remove(warning_index);
            }
        });
        warnings::publish_dismissals(warning_dismissal_update(state));
        let outputs = shell_outputs(state);
        settle_warning_window(state, &outputs, true);
        return DesktopAction::None;
    }
    let selected = layout
        .rows
        .iter()
        .find(|row| row.rectangle.contains(state.pointer))
        .and_then(|row| warnings.get(row.warning));
    if selected.is_some_and(Warning::is_saved_settings) {
        return DesktopAction::RetryPersistentStateRead;
    }
    if selected.is_some_and(Warning::is_background_work_unavailable) {
        return DesktopAction::RetryBackgroundWork;
    }
    if let Some(key) = selected.and_then(Warning::dependency_update_key) {
        return prepare_upgrade_chat(state, output, DEPENDENCY_UPDATES_PARAMETER, key);
    }
    if let Some(key) = selected.and_then(Warning::official_update_key) {
        return prepare_upgrade_chat(state, output, DEPENDENCY_UPDATES_PARAMETER, key);
    }
    if let Some(release) = selected.and_then(Warning::rust_toolchain_upgrade) {
        return prepare_upgrade_chat(state, output, RUST_TOOLCHAIN_UPGRADE_PARAMETER, release);
    }
    if let Some(command) = selected.and_then(TerminalCommand::of) {
        return open_terminal_command(state, output, command);
    }
    let Some(application) = selected.and_then(|warning| warning.application.as_deref()) else {
        return DesktopAction::None;
    };
    // Ignores clicks on apps removed from the catalog since the last warning snapshot; the next
    // collector pass drops their rows.
    let applications = catalog_applications();
    let Some(application) = applications
        .iter()
        .find(|candidate| candidate.id == application)
    else {
        return DesktopAction::None;
    };
    update_generation_state(state, |generation| generation.warning_window = None);
    if let Some(section) = selected.and_then(|warning| warning.section.as_deref()) {
        return activation::reach_application(state, &application.id, Some(section), None);
    }
    launch_catalog_application(application, output)
}

/// Closes the warning window and delegates upgrade-chat preparation (`parameter` = row identity) to
/// Mutator: raises an existing window for a bounded background run via its shared roster, or
/// launches Mutator.
fn prepare_upgrade_chat(
    state: &mut DesktopState,
    output: ShellOutput,
    parameter: &str,
    key: &str,
) -> DesktopAction {
    let existing = state.windows.iter().find_map(|window| {
        (window.mapped && window.application_id.as_deref() == Some(MUTATOR_APPLICATION_ID))
            .then_some(window.id)
    });
    let request = if existing.is_some() {
        format!("prepare:{key}")
    } else {
        key.to_owned()
    };
    let parameters = BTreeMap::from([(parameter.to_owned(), request.into_bytes())]);
    if !application_spec(MUTATOR_APPLICATION_ID)
        .is_some_and(|spec| validate_launch_parameters(&spec, &parameters).is_ok())
    {
        return DesktopAction::None;
    }
    update_generation_state(state, |generation| generation.warning_window = None);
    if let Some(window) = existing {
        reach_window_desktop(state, window);
        activate_window(state, window);
        return DesktopAction::StartBackgroundJob {
            job: next_background_job(state),
            application_id: MUTATOR_APPLICATION_ID.to_owned(),
            parameters,
            timeout_millis: 30_000,
        };
    }
    launch_application(
        MUTATOR_APPLICATION_ID,
        centered_in_work_area(output, MUTATOR_WIDTH, MUTATOR_HEIGHT),
        LaunchSize::Desktop,
        parameters,
    )
}

/// Polls the canonical checkout helper: daily network audit is cached while intervening ticks
/// inspect local inputs so landed updates clear promptly, and push scheduler-only state to the
/// warning collector every tick (including after reload).
pub(super) fn poll_dependency_updates(state: &mut DesktopState) -> DesktopAction {
    let now = seeddesk_core::clock::wall()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let action = schedule_dependency_scan(state, session_home(), now);
    warnings::publish_update_checks(generation_state(state).update_checks);
    action
}

/// Use handshake home, never HOME (broker clears env); skip without noting before handshake.
pub(super) fn schedule_dependency_scan(
    state: &mut DesktopState,
    home: Option<&Path>,
    now: u64,
) -> DesktopAction {
    let Some(home) = home else {
        return DesktopAction::None;
    };
    if generation_state(state).dependency_scan_job.is_none()
        && std::fs::symlink_metadata(seeddesk_ui::network_activity::official_check_request(home))
            .is_ok_and(|metadata| metadata.is_file())
    {
        return start_update_scan(state, "official:scan-now");
    }
    let choices = seeddesk_ui::network_activity::path_for_home(home);
    // Without Maintainer Mode the checks of SeedDesk's own sources neither
    // run nor are expected to, whatever their switches say.
    let maintainer_mode = seeddesk_ui::network_activity::read_maintainer_mode(home);
    schedule_dependency_scan_with_preferences(state, now, || {
        seeddesk_ui::network_activity::read(&choices)
            .map(|choices| choices.for_maintainer_mode(maintainer_mode))
            .inspect_err(|error| {
                eprintln!("SeedDesk automatic update checks are paused: {error}");
            })
    })
}

pub(super) fn schedule_dependency_scan_with_preferences(
    state: &mut DesktopState,
    now: u64,
    preferences: impl FnOnce() -> Result<seeddesk_ui::network_activity::Preferences, String>,
) -> DesktopAction {
    let generation = generation_state(state);
    if generation.dependency_scan_job.is_some()
        || (now < generation.dependency_scan_after && generation.dependency_scan_after - now <= 300)
    {
        return DesktopAction::None;
    }
    // Unreadable preference choices (`None`) never authorize automatic network checks; recording
    // `None` lets stale-check warnings report the read failure instead of blaming user choice.
    let choices = preferences().ok();
    update_generation_state(state, |generation| {
        generation.dependency_scan_after = now.saturating_add(300);
        generation.update_checks.note_choices(choices, now);
    });
    if !choices.is_some_and(seeddesk_ui::network_activity::Preferences::any_enabled) {
        return DesktopAction::None;
    }
    start_update_scan(state, "scan")
}

fn start_update_scan(state: &mut DesktopState, request: &str) -> DesktopAction {
    let job = next_background_job(state);
    update_generation_state(state, |generation| {
        generation.dependency_scan_job = Some(job);
    });
    DesktopAction::StartBackgroundJob {
        job,
        application_id: MUTATOR_APPLICATION_ID.to_owned(),
        parameters: BTreeMap::from([(
            DEPENDENCY_UPDATES_PARAMETER.to_owned(),
            request.as_bytes().to_vec(),
        )]),
        timeout_millis: 300_000,
    }
}

pub(super) fn dependency_scan_ended(
    state: &mut DesktopState,
    job: u64,
    outcome: BackgroundJobOutcome,
) {
    if generation_state(state).dependency_scan_job != Some(job) {
        return;
    }
    update_generation_state(state, |generation| {
        generation.dependency_scan_job = None;
        generation.update_checks.last_outcome = Some(outcome);
    });
}

pub(super) fn scroll_warning_window(state: &mut DesktopState, vertical: f64) -> bool {
    if warning_controls_blocked(state.pointer) {
        return true;
    }
    let Some((_, layout)) = open_warning_window(state) else {
        return false;
    };
    if !layout.panel.contains(state.pointer) {
        return false;
    }
    let rows = (vertical * WARNING_WINDOW_SCROLL_ROWS).round() as i64;
    let page = i64::try_from(layout.shown).unwrap_or(i64::MAX);
    scroll_warning_window_by(state, &layout, rows.clamp(-page, page));
    true
}

fn scroll_warning_window_by(state: &mut DesktopState, layout: &WarningWindowLayout, rows: i64) {
    if rows == 0 {
        return;
    }
    let last = warning_count().saturating_sub(layout.shown);
    let first = (i64::try_from(layout.first)
        .unwrap_or(i64::MAX)
        .saturating_add(rows))
    .clamp(0, i64::try_from(last).unwrap_or(i64::MAX)) as usize;
    update_generation_state(state, |generation| {
        if let Some(window) = generation.warning_window.as_mut() {
            window.first = first;
        }
    });
}

/// Positions the warning list from the scrollbar thumb's top edge `thumb_y`; returns `false` if the
/// window is no longer open.
pub(super) fn drag_warning_window_thumb(state: &mut DesktopState, thumb_y: f64) -> bool {
    let Some((_, layout)) = open_warning_window(state) else {
        return false;
    };
    let hidden = warning_count().saturating_sub(layout.shown);
    let target = layout
        .scrollbar
        .and_then(|(track, thumb)| row_at_thumb(track, thumb, hidden, thumb_y));
    if let Some(first) = target {
        scroll_warning_window_by(
            state,
            &layout,
            i64::try_from(first).unwrap_or(i64::MAX) - i64::try_from(layout.first).unwrap_or(0),
        );
    }
    true
}

pub(super) struct CalendarLayout {
    pub(super) panel: Rect,
    pub(super) previous: Rect,
    pub(super) title: Rect,
    pub(super) next: Rect,
    pub(super) weekdays: Rect,
    pub(super) grid: Rect,
    pub(super) settings: Rect,
}

pub(super) fn calendar_panel_width() -> i32 {
    let s = shell_spacing();
    shell_px(s.calendar_padding) * 2 + shell_px(s.calendar_cell_width) * CALENDAR_COLUMNS
}

pub(super) fn calendar_panel_height() -> i32 {
    let s = shell_spacing();
    shell_px(s.calendar_padding) * 2
        + shell_px(s.calendar_header_height)
        + shell_px(s.calendar_row_gap)
        + shell_px(s.calendar_weekday_height)
        + shell_px(s.calendar_cell_height) * CALENDAR_ROWS
        + shell_px(s.calendar_settings_gap)
        + shell_px(s.calendar_settings_height)
        + shell_px(s.calendar_settings_margin)
}

pub(super) fn calendar_layout(output: ShellOutput) -> Option<CalendarLayout> {
    if !output.shows_bar() {
        return None;
    }
    let s = shell_spacing();
    let padding = shell_px(s.calendar_padding);
    let step_width = shell_px(s.calendar_step_width);
    let settings_height = shell_px(s.calendar_settings_height);
    let clock = bar_status(output).clock?;
    let area = clear_of_bar(output);
    let gutter = if locale_preferences().week_numbers() {
        shell_px(s.calendar_week_number_width)
    } else {
        0
    };
    let width = calendar_panel_width() + gutter;
    let height = calendar_panel_height();
    if width + shell_px(s.clock_margin) > area.width || height > area.height {
        return None;
    }
    let panel = panel_on_bar(
        output,
        width,
        height,
        PanelAlong::End(output.edge.end(clock)),
    );
    let header = Rect {
        x: panel.x + padding,
        y: panel.y + padding,
        width: panel.width - padding * 2,
        height: shell_px(s.calendar_header_height),
    };
    let previous = Rect {
        width: step_width,
        ..header
    };
    let next = Rect {
        x: header.right() - step_width,
        width: step_width,
        ..header
    };
    let weekdays = Rect {
        x: header.x + gutter,
        width: header.width - gutter,
        y: header.bottom() + shell_px(s.calendar_row_gap),
        height: shell_px(s.calendar_weekday_height),
    };
    Some(CalendarLayout {
        settings: Rect {
            x: panel.x + padding,
            y: panel.bottom() - shell_px(s.calendar_settings_margin) - settings_height,
            width: panel.width - padding * 2,
            height: settings_height,
        },
        panel,
        previous,
        title: Rect {
            x: previous.right(),
            width: next.x - previous.right(),
            ..header
        },
        next,
        weekdays,
        grid: Rect {
            y: weekdays.bottom(),
            height: calendar_cell_height() * CALENDAR_ROWS,
            x: weekdays.x,
            width: weekdays.width,
        },
    })
}

pub(super) fn calendar_column(row: Rect, column: i32) -> Rect {
    Rect {
        x: row.x + calendar_cell_width() * column,
        width: calendar_cell_width(),
        ..row
    }
}

pub(super) fn calendar_cell(grid: Rect, index: i32) -> Rect {
    calendar_column(
        Rect {
            y: grid.y + calendar_cell_height() * (index / CALENDAR_COLUMNS),
            height: calendar_cell_height(),
            ..grid
        },
        index % CALENDAR_COLUMNS,
    )
}

pub(super) fn centered_in_work_area(
    output: ShellOutput,
    requested_width: i32,
    requested_height: i32,
) -> Rect {
    let area = work_area(output);
    let width = requested_width.min(area.width);
    let height = requested_height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}
