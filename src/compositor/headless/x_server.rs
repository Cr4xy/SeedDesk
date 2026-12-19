//! An application's own X server in a headless session.
//!
//! A live broker gives every launch whose registry entry asks for an X
//! display a server of its own: the pinned Xwayland in the account runtime,
//! started as that account through the fixed spawner in the launch's own
//! mount namespace, managed by the broker's own window manager, and named
//! by a helper the broker starts as
//! the desktop user. A headless session that asks for X servers
//! ([`HeadlessStart::x_servers`]) runs that same path — the launcher, its
//! release check, `start_xwayland`, the readiness event, the window manager,
//! the settings, the clipboard offer, the display scales and the primary
//! output — with the pinned server `build-xserver` built into the checkout,
//! and changes only what a sealed test cannot do, each behind the session's
//! [`SessionHarness`](super::generations::SessionHarness):
//!
//! - the server is the checkout's own build, owned by the test's account,
//!   rather than the installed account runtime ([`pinned_x_server`]); it is still
//!   a regular file, and still has to say it is the pinned release;
//! - its launcher states the search path and becomes the server, with no
//!   installed spawner: the test already is the desktop user; and it asks the
//!   server to draw in
//!   software with no GLX, because the seal has no GPU to find;
//! - the broker names its window manager as the ordinary client it already
//!   is, rather than through a helper that is the broker's own executable;
//! - a launch stands in no mount namespace of its own, so the display number
//!   is claimed only by the X server library, in the sealed `/tmp` every
//!   process of the test shares, and no private view of the server is laid
//!   over `/tmp/.X11-unix`.
//!
//! The server a stand-in's launch is given is started when the launch is
//! recorded and is the launch's from its first moment
//! ([`Runtime::start_stand_in_x_server`]): every window a client maps on it
//! is adopted as that launch's. A live broker holds the launch's process back
//! until the server's window manager has said what it is; a stand-in has no
//! process to hold, and a test connects its X clients only once
//! [`HeadlessSession::x_display`] has seen the window manager attach, which
//! is the moment a live broker lets the process in.
//!
//! The server is an external program on real time: it starts, says it is
//! ready and answers its clients whenever the machine lets it, which is why
//! a test waits for each of those with `wait_for` and asserts nothing about
//! when. Its key repeat runs on its own real-time timers, so the scenarios'
//! X clients turn the server's autorepeat off ([`super::x_probe`]).

use super::launches::{launch_pid, StartedLaunch};
use super::*;

/// The pinned X server a headless session's launches are given: the one
/// `build-xserver` built into this checkout, which is the build the runtime
/// installs and every VM job hosts X11 on.
pub(super) fn pinned_x_server() -> Result<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/release/Xwayland");
    if !path.is_file() {
        bail!(
            "the headless session gives its launches SeedDesk's own X server, and {} does not \
             exist; run HeadlessSession tests with `make focused CMD='python3 -B \
             scripts/headless_test.py NAME...'`, which builds it and the desktop generation first",
            path.display()
        );
    }
    Ok(path)
}

/// Mirrors live session startup before any X display request: verifies the Xwayland launcher and
/// opens the X socket directory, failing upfront instead of refusing launches later.
pub(super) fn prepare(
    session: &ApplicationSession,
    host: &ApplicationHost,
) -> Result<(Option<String>, Option<OwnedFd>)> {
    if let Some(refusal) = install_xwayland_launcher(session, host) {
        bail!("the headless session's X server is unusable: {refusal}");
    }
    // This sealed /tmp has no host package. Supply its fixture equivalent
    // before the broker performs the same read-only startup verification.
    match fs::DirBuilder::new()
        .mode(0o1777)
        .create(X11_SOCKET_DIRECTORY)
    {
        Ok(()) => fs::set_permissions(X11_SOCKET_DIRECTORY, fs::Permissions::from_mode(0o1777))?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    ensure_x11_socket_directory(session)?;
    let directory = File::open(X11_SOCKET_DIRECTORY)
        .with_context(|| format!("hold {X11_SOCKET_DIRECTORY} open"))?;
    Ok((None, Some(OwnedFd::from(directory))))
}

impl generations::SessionHarness {
    /// Only the headless fixture owns this sealed directory as its account;
    /// the production verifier always requires the host package's root owner.
    pub(in crate::compositor) fn verify_x11_socket_directory(&self) -> Result<()> {
        let metadata = fs::symlink_metadata(X11_SOCKET_DIRECTORY)?;
        ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o7777 == 0o1777,
            "the headless X11 fixture directory changed owner, type or mode"
        );
        Ok(())
    }

    /// The X server this session's launches are given, in place of the one
    /// the managed service names: the checkout's pinned build, which the
    /// test's own account owns. It is still no symbolic link.
    pub(in crate::compositor) fn x_server(&self) -> Result<PathBuf> {
        let server = self
            .x_server
            .clone()
            .context("this headless session's test asked for no X server")?;
        let metadata = fs::symlink_metadata(&server)
            .with_context(|| format!("inspect the pinned X server {}", server.display()))?;
        ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "the pinned X server {} is not a regular file",
            server.display()
        );
        Ok(server)
    }

    /// Force software rendering with no GLX because the sealed /dev has no GPU and NVIDIA's EGL
    /// vendor can fault during probe.
    pub(in crate::compositor) fn x_server_launcher_script(
        &self,
        interpreter: &Path,
        server: &Path,
    ) -> String {
        format!(
            "#!{}\nPATH={APPLICATION_PATH}\nexport PATH\nXWAYLAND_NO_GLAMOR=1\nexport XWAYLAND_NO_GLAMOR\nexec {} \"$@\" -extension GLX\n",
            interpreter.display(),
            server.display()
        )
    }
}

impl Runtime {
    /// Starts an X server for a stand-in launch via `start_xwayland` and immediately binds its
    /// process root and serial as the live broker does when spawning a launch.
    pub(in crate::compositor) fn start_stand_in_x_server(
        &mut self,
        application_id: &str,
        placement: LaunchPlacement,
        launch_context: u64,
        serial: u64,
    ) -> Result<u32> {
        let runtime_directory = self
            .application_runtime_root
            .join(format!("x-server-{serial}"));
        fs::create_dir_all(&runtime_directory)?;
        // The broker's own namespace, which is where every helper of the
        // server stands in a session whose launches stand in none of their
        // own.
        let namespace = Arc::new(self.broker_mount_namespace.try_clone()?);
        let display_number = self.start_xwayland(
            application_id,
            &runtime_directory,
            placement,
            launch_context,
            &namespace,
            &runtime_directory,
        )?;
        let instance = self
            .wayland
            .xwayland
            .iter_mut()
            .find(|instance| instance.display_number == display_number)
            .expect("the X server was retained as it started");
        instance.launch_pid = Some(launch_pid(serial));
        instance.application_instance = Some(DesktopApplicationInstance::Launch { serial });
        let client = instance.client.clone();
        self.wayland.charge_x_server_to(
            &client,
            application_id,
            DesktopApplicationInstance::Launch { serial },
        );
        Ok(display_number)
    }
}

impl HeadlessSession {
    /// The display number of the X server `launch` was given, once its
    /// window manager has attached: the moment a live broker lets the
    /// launch's process in, and after which a client of it is answered.
    pub(super) fn x_display(&mut self, launch: &StartedLaunch) -> u32 {
        let display = launch
            .x_display
            .expect("the launch was given no X server: its session asks for X servers with HeadlessStart::x_servers, and its application for an X display");
        self.wait_for("the launch's X server to say what it is", |session| {
            let instance = session
                .runtime
                .wayland
                .xwayland
                .iter()
                .find(|instance| instance.display_number == display);
            let stopped = instance.is_none_or(|instance| {
                session
                    .runtime
                    .wayland
                    .display_handle
                    .backend_handle()
                    .get_client_data(instance.client.id())
                    .is_err()
            });
            assert!(
                !stopped,
                "the launch's X server on :{display} stopped before it said what it is; its error stream is in the test's output"
            );
            instance.is_some_and(|instance| instance.xwm.is_some())
        });
        display
    }
}
