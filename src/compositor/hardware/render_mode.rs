use super::*;
use rendering::render_mode::{self, RenderMode};
use smithay::reexports::calloop::{generic::Generic, Interest, Mode, PostAction};

/// The render mode the broker starts its render daemons in
/// ([`rendering::render_mode`]), kept current by a watch on its file.
#[derive(Debug, Default)]
pub(super) struct RenderModeState {
    mode: RenderMode,
    /// The directory holding the file; `None` for a session with no
    /// configuration directory, and under the headless harness, which runs
    /// in `auto` and never reads the person's files.
    directory: Option<PathBuf>,
}

impl RenderModeState {
    pub(super) fn of_session() -> Self {
        let mut state = Self {
            mode: RenderMode::Auto,
            directory: rendering::render_mode::directory(),
        };
        state.reread();
        state.report();
        state
    }

    pub(super) fn mode(&self) -> RenderMode {
        self.mode
    }

    /// Reads the file again, answering whether the mode changed. A file
    /// that names no mode is `auto`, and why is reported.
    fn reread(&mut self) -> bool {
        let Some(directory) = self.directory.as_deref() else {
            return false;
        };
        let (mode, problem) = render_mode::read_in(directory);
        if let Some(problem) = problem {
            warn!(
                event = "render_mode_unreadable",
                path = %directory.join(render_mode::FILE_NAME).display(),
                %problem,
                "the render mode file is ignored, so the desktop renders in auto mode"
            );
        }
        std::mem::replace(&mut self.mode, mode) != mode
    }

    fn report(&self) {
        info!(
            event = "render_mode",
            mode = self.mode.word(),
            path = %self
                .directory
                .as_deref()
                .map(|directory| directory.join(render_mode::FILE_NAME))
                .unwrap_or_default()
                .display(),
            "render daemons start in this render mode"
        );
    }
}

impl RenderModeState {
    /// Rereads the file and moves every device on mode change: restarts daemon hosts (retrying
    /// failed daemons), stops all daemons under `broker`, and returns true so the caller redraws.
    pub(in crate::compositor) fn follow_file<'a>(
        &mut self,
        renderer: &Path,
        devices: impl IntoIterator<
            Item = (
                Option<&'a mut rendering::daemon_host::RenderDaemonHost>,
                &'a mut Option<PathBuf>,
            ),
        >,
    ) -> bool {
        if !self.reread() {
            return false;
        }
        self.report();
        for (host, given_up) in devices {
            if let Some(host) = host {
                host.apply_render_mode(self.mode, renderer.to_path_buf());
            }
            *given_up = None;
        }
        true
    }

    #[cfg(test)]
    pub(in crate::compositor) fn in_directory(directory: &Path) -> Self {
        let mut state = Self {
            mode: RenderMode::Auto,
            directory: Some(directory.to_path_buf()),
        };
        state.reread();
        state
    }
}

impl Runtime {
    /// Watches the render mode file, so changing it moves every device to
    /// the new mode without Restart SeedDesk ([`Self::render_mode_file_changed`]).
    /// Without a watch, a change takes effect at the next Restart SeedDesk.
    pub(super) fn watch_render_mode(&mut self) {
        let Some(directory) = self.render_mode.directory.clone() else {
            return;
        };
        let watched = render_mode::RenderModeWatch::new(&directory)
            .map_err(anyhow::Error::from)
            .and_then(|watch| {
                self.loop_handle
                    .insert_source(
                        Generic::new(watch, Interest::READ, Mode::Level),
                        move |_, watch, runtime| {
                            match watch.take() {
                                Ok(true) => runtime.render_mode_file_changed(),
                                Ok(false) => {}
                                Err(error) => warn!(
                                    event = "render_mode_unwatched",
                                    error = %error,
                                    "changes to the render mode file may take effect only at the next Restart SeedDesk"
                                ),
                            }
                            Ok(PostAction::Continue)
                        },
                    )
                    .map(|_| ())
                    .map_err(|error| anyhow!("watch the render mode file: {}", error.error))
            });
        if let Err(error) = watched {
            warn!(
                event = "render_mode_unwatched",
                error = %format_args!("{error:#}"),
                "changes to the render mode file take effect at the next Restart SeedDesk"
            );
        }
    }

    fn render_mode_file_changed(&mut self) {
        let renderer = self.active_renderer_executable().to_path_buf();
        let changed = self.render_mode.follow_file(
            &renderer,
            self.devices.values_mut().map(|device| {
                (
                    device.render_daemon.as_mut(),
                    &mut device.render_daemon_failed_binary,
                )
            }),
        );
        if changed {
            // The next frame serves the restart, or starts a first daemon.
            self.wayland.redraw_requested.everything();
            for node in self.devices.keys().copied().collect::<Vec<_>>() {
                self.settle_world_wakes(node);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::renderer_protocol::RendererBackendKind;

    #[test]
    fn a_change_of_the_file_counts_only_when_it_names_another_mode() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = RenderModeState {
            mode: RenderMode::Auto,
            directory: Some(directory.path().to_path_buf()),
        };
        let file = directory.path().join(render_mode::FILE_NAME);
        assert!(!state.reread(), "no file is auto, as before");

        seeddesk_atomic_file::write(&file, b"gles\n").unwrap();
        assert!(state.reread());
        assert_eq!(state.mode(), RenderMode::Tier(RendererBackendKind::Gles3));
        seeddesk_atomic_file::write(&file, b"GLES").unwrap();
        assert!(!state.reread());

        seeddesk_atomic_file::write(&file, b"broker").unwrap();
        assert!(state.reread());
        assert_eq!(state.mode(), RenderMode::Broker);
        seeddesk_atomic_file::write(&file, b"fastest").unwrap();
        assert!(state.reread());
        assert_eq!(state.mode(), RenderMode::Auto);
        std::fs::remove_file(&file).unwrap();
        assert!(!state.reread());

        let mut harness = RenderModeState::default();
        assert!(!harness.reread());
        assert_eq!(harness.mode(), RenderMode::Auto);
    }
}
