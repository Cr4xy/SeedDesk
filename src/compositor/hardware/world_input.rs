//! Feeding the session to a theme's world module, and following its answers.
//!
//! A render daemon that runs a world module (`FrameReady::world_active`) is
//! told before each frame what happened since the last one: pointer events,
//! window geometry and the display layout, all anonymous. Everything here asks
//! [`RenderDaemonHost::runs_world`] first, so a session whose theme has no
//! world gathers nothing, sends nothing and arms no timer.
//!
//! [`RenderDaemonHost::runs_world`]: rendering::daemon_host::RenderDaemonHost::runs_world

use super::hardware_outputs::surface_tree_back_to_front;
use super::*;
use crate::desktop_protocol::{
    DisplayPower, ThemeSynthVoice, MAX_THEME_SYNTH_VOICES, SCENE_UNITS_PER_PIXEL,
};
use crate::performance::BrokerFrameReason;
use rendering::world_feed::{
    MorphStage, WakeTimer, WorldAnswer, WorldChrome, WorldDisplay, WorldFacts, WorldTransition,
    WorldWindow,
};
use seeddesk_core::renderer_protocol::WireSynthVoice;

/// The display of [`Runtime::virtual_world`], by its daemon's number: it
/// stands for every display of a headless session, which has no device.
#[cfg(test)]
pub(in crate::compositor) const VIRTUAL_WORLD_OUTPUT: u32 = 1;

/// Now, on the clock of `SubmitFrame::target_present_ns` in milliseconds.
fn world_clock_ms() -> f64 {
    crate::clock::behaviour_monotonic().as_secs_f64() * 1000.0
}

fn world_rect(rectangle: Rect) -> [f32; 4] {
    [
        rectangle.x as f32,
        rectangle.y as f32,
        rectangle.width.max(0) as f32,
        rectangle.height.max(0) as f32,
    ]
}

fn world_point(point: crate::model::Point) -> [f32; 2] {
    [point.x as f32, point.y as f32]
}

/// `surface` as a world module is told of it: the part of the desktop it
/// shows, at the scale the daemon draws that. A mirror stands exactly where
/// its source does.
pub(in crate::compositor) fn world_display(
    output_id: u32,
    surface: &SurfaceRuntime,
) -> WorldDisplay {
    let grid = surface.grid();
    WorldDisplay {
        output_id,
        bounds: world_rect(grid.rectangle),
        scale: grid.scale_percent.max(1) as f32 / 100.0,
    }
}

impl WaylandState {
    /// Whether a window shows one of SeedDesk's cards or a private field, on
    /// any display and under any theme.
    fn shows_private_window(&self) -> bool {
        self.presented_card_windows().next().is_some()
            || self.sensitive_input_surface().is_some()
            || self.windows.iter().any(WindowRecord::shows_sensitive_input)
    }

    /// Whether the session shows something no world module may learn about
    /// from the pointer or the windows.
    pub(super) fn withholds_world_input(&self) -> bool {
        let appearance = &self.desktop_appearance;
        appearance.scene_plane == ScenePlane::Exclusive
            || appearance.lock_screen
            || appearance.credential_prompt
            || self.desktop_power.lock_required
            || self.shows_private_window()
    }

    /// The theme a world module's voices belong to.
    pub(super) fn world_theme(&self) -> Option<WorldTheme> {
        self.desktop_appearance
            .gpu_scene
            .theme_hint
            .as_ref()
            .map(WorldTheme::of)
    }

    /// Whether voices a world module asks for may be heard.
    pub(super) fn world_audio_allowed(&self) -> bool {
        let appearance = &self.desktop_appearance;
        appearance
            .gpu_scene
            .theme_hint
            .as_ref()
            .is_some_and(|hint| hint.event_sounds)
            && self.desktop_power.display_power == DisplayPower::On
            && !self.withholds_world_input()
    }

    /// Takes in the impulses an adopted answer carried.
    pub(in crate::compositor) fn keep_control_impulses(
        &mut self,
        impulses: &[crate::desktop_protocol::DesktopControlImpulse],
    ) {
        self.world_control_impulses.adopt(impulses);
    }

    /// The session as a frame drawn for `at` finds it.
    fn world_facts(
        &mut self,
        displays: Vec<WorldDisplay>,
        at: Instant,
        pointer_withheld: bool,
        chrome_bends: bool,
        (deform_granted, link_controls, react_to_windows): (bool, bool, bool),
    ) -> WorldFacts {
        let withheld = self.withholds_world_input();
        let windows = if withheld {
            Vec::new()
        } else {
            self.world_windows(at, chrome_bends)
        };
        // Only what the theme's access allows is gathered at all.
        let gpu = &self.desktop_appearance.gpu_scene;
        let chrome = WorldChrome {
            link_controls,
            react_to_windows,
            slots: gpu
                .chrome_slots
                .iter()
                .filter(|slot| match slot.kind {
                    crate::desktop_protocol::DesktopChromeSlotKind::PanelBarSpare => link_controls,
                    crate::desktop_protocol::DesktopChromeSlotKind::WindowTitleSpare => {
                        react_to_windows
                    }
                })
                .filter_map(|slot| {
                    let output = *self.desktop_outputs.get(slot.output_index as usize)?;
                    Some((output, slot.clone()))
                })
                .collect(),
            impulses: self.world_control_impulses.kept().to_vec(),
        };
        WorldFacts {
            now_ms: world_clock_ms(),
            windows,
            displays,
            withheld,
            pointer_withheld,
            host_card_shown: self.shows_private_window(),
            audio_enabled: self.world_audio_allowed(),
            still: self
                .desktop_appearance
                .gpu_scene
                .theme_hint
                .as_ref()
                .is_some_and(|hint| hint.reduce_motion),
            handling: !self.pressed_pointer_buttons.is_empty(),
            deform_granted,
            chrome,
        }
    }

    /// `chrome_bends` when the daemon bends a window's title bar with it.
    fn world_windows(&mut self, at: Instant, chrome_bends: bool) -> Vec<WorldWindow> {
        let mut bendable = Vec::new();
        let mut windows: Vec<WorldWindow> = self
            .windows
            .iter()
            .filter(|window| window.shell.alive() && window.mapped && !window.awaiting_placement)
            .map(|window| {
                let shown = window.presented();
                let visual = self
                    .desktop_appearance
                    .gpu_scene
                    .windows
                    .iter()
                    .find(|visual| visual.window == window.id);
                // A bend of the desktop's own takes precedence. A window
                // effect does not: the daemon draws it through the bend.
                let bent_already = visual.is_some_and(|visual| visual.deform.is_some());
                let whole = shown
                    && !bent_already
                    && (chrome_bends || window.presentation.frame.is_none())
                    && window.presentation.content_fit.is_none();
                bendable.push(
                    window
                        .surface()
                        .filter(|_| whole)
                        .filter(|surface| surface_tree_back_to_front(surface).len() == 1),
                );
                let transition = visual
                    .and_then(|visual| visual.track.as_ref())
                    .map(|track| WorldTransition {
                        track: track.id,
                        progress: self.presentation_tracks.progress(track, at),
                        fades_out: track.samples.last().is_some_and(|last| last.opacity == 0),
                        toward: visual.and_then(|visual| visual.toward).map(|toward| {
                            toward.map(|value| value as f32 / SCENE_UNITS_PER_PIXEL as f32)
                        }),
                        morph: MorphStage::of(track, self.presentation_tracks.elapsed(track, at)),
                    });
                WorldWindow {
                    id: window.id,
                    rect: world_rect(window.rectangle),
                    shown,
                    focused: self.focused_window == Some(window.id),
                    minimized: window.presentation.minimized,
                    maximized: window.presentation.maximized,
                    surface: None,
                    transition,
                }
            })
            .collect();
        for (window, surface) in windows.iter_mut().zip(bendable) {
            window.surface = surface.map(|surface| self.renderer_surface_id(&surface));
        }
        windows
    }
}

/// What names a theme: its reference, its commit and whether it is a preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct WorldTheme(String, Option<String>, bool);

impl WorldTheme {
    pub(super) fn of(hint: &crate::desktop_protocol::ActiveThemeHint) -> Self {
        Self(hint.reference.clone(), hint.commit.clone(), hint.preview)
    }
}

impl Runtime {
    /// The session as a frame drawn for `at` finds it.
    /// `chrome_bends` when the daemon told of it bends a window's title bar
    /// with the window.
    pub(in crate::compositor) fn world_facts(
        &mut self,
        displays: Vec<WorldDisplay>,
        at: Instant,
        chrome_bends: bool,
    ) -> WorldFacts {
        let pointer_withheld = self.withholds_world_pointer();
        // Fails closed: a theme whose access is unknown, refused or not yet
        // vouched for bends nothing.
        let granted = |operation| {
            self.active_desktop_theme_access()
                .is_some_and(|access| access.operations.contains(&operation))
        };
        use crate::desktop_protocol::DesktopThemeOperation::{
            DeformWindows, LinkControls, ReactToWindows,
        };
        let access = (
            granted(DeformWindows),
            granted(LinkControls),
            granted(ReactToWindows),
        );
        self.wayland
            .world_facts(displays, at, pointer_withheld, chrome_bends, access)
    }

    /// Whether no world module may learn of the pointer: under all that
    /// withholds input, and while the on-screen keyboard shows, where the
    /// pointer says what is typed.
    fn withholds_world_pointer(&self) -> bool {
        self.wayland.withholds_world_input() || !self.input_routing.shell.regions.is_empty()
    }

    /// Whether a display the broker draws for `reason` shows nothing that any
    /// protection may apply to, so what the render daemon last saw there no
    /// longer counts.
    ///
    /// Only direct scanout answers for that: it shows one window and none of
    /// the desktop's own scene, where a dialog could stand that the broker
    /// cannot tell from its other art. Any other frame of the broker's leaves
    /// the daemon's lockdown until the daemon draws the display again, which
    /// it does with the background behind nearly every one.
    pub(in crate::compositor) fn world_display_unprotected(
        &self,
        reason: BrokerFrameReason,
        private: PrivateShown,
    ) -> bool {
        reason == BrokerFrameReason::DirectScanout
            && self.wayland.desktop_appearance.scene_plane == ScenePlane::Chrome
            && !private.on_display
            && !self.withholds_world_pointer()
    }

    /// Tells `node`'s world module how the session stands, ahead of the frame
    /// of `crtc` that steps it. Does nothing without one.
    pub(super) fn feed_world(&mut self, node: DrmNode, crtc: crtc::Handle) -> Result<()> {
        let Some(device) = self.devices.get(&node).filter(|device| {
            device
                .render_daemon()
                .is_some_and(|daemon| daemon.runs_world())
        }) else {
            return Ok(());
        };
        let mut displays: Vec<WorldDisplay> = device
            .surfaces
            .iter()
            .map(|(crtc, surface)| world_display(u32::from(*crtc), surface))
            .collect();
        displays.sort_by_key(|display| display.output_id);
        let Some(at) = device
            .surfaces
            .get(&crtc)
            .map(|surface| crate::clock::behaviour() + refresh_period(surface.mode))
        else {
            return Ok(());
        };
        let chrome_bends = self
            .devices
            .get(&node)
            .and_then(DeviceRuntime::render_daemon)
            .is_some_and(|daemon| daemon.moves_window_chrome());
        let facts = self.world_facts(displays, at, chrome_bends);
        let owes = match self.render_daemon_mut(node) {
            Some(daemon) => daemon.send_world_step(&facts)?,
            None => false,
        };
        if owes {
            if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                surface.owe_daemon_frame();
            }
        }
        Ok(())
    }

    /// Follows what `crtc`'s frame said about `node`'s world module.
    pub(super) fn follow_world(&mut self, node: DrmNode, crtc: crtc::Handle, world: &WorldAnswer) {
        let wake_after_ms = match self.render_daemon_mut(node) {
            Some(daemon) if daemon.runs_world() => daemon.world_mut().next_frame(
                u32::from(crtc),
                world.wake_after_ms,
                world_clock_ms(),
            ),
            _ => world.wake_after_ms,
        };
        if world.began || wake_after_ms == Some(0) {
            if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                surface.owe_daemon_frame();
            }
        }
        if let Some(device) = self.devices.get_mut(&node) {
            let runs_world = device
                .render_daemon()
                .is_some_and(|daemon| daemon.runs_world());
            let timer = device.world_wakes.answered(
                runs_world,
                u32::from(crtc),
                wake_after_ms,
                crate::clock::behaviour(),
            );
            self.set_world_timer(node, timer);
        }
        if !world.synth_voices.is_empty() {
            // Never from within a frame: an event may be answered at once.
            let voices = theme_voices(&world.synth_voices);
            let theme = self.wayland.world_theme();
            self.loop_handle
                .insert_idle(move |runtime| runtime.sound_world_voices(theme, voices));
        }
    }

    /// Hands the voices of `theme`'s world module to the desktop, which plays
    /// them. Asked again here, because the session may have locked or taken
    /// another theme since the frame.
    pub(in crate::compositor) fn sound_world_voices(
        &mut self,
        theme: Option<WorldTheme>,
        voices: Vec<ThemeSynthVoice>,
    ) {
        if !voices.is_empty()
            && theme == self.wayland.world_theme()
            && self.wayland.world_audio_allowed()
        {
            self.dispatch_desktop_event(DesktopEvent::ThemeSynthVoices { voices });
        }
    }

    /// `crtc` is drawn without `node`'s daemon. Where it is `unprotected`, what
    /// its last daemon frame showed stops holding the world back on the other
    /// displays.
    pub(super) fn output_left_world(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        unprotected: bool,
    ) {
        let output_id = u32::from(crtc);
        let Some(device) = self.devices.get_mut(&node) else {
            return;
        };
        let Some(daemon) = device.render_daemon.as_mut() else {
            return;
        };
        let told = daemon.output_left_daemon(output_id, unprotected);
        if told {
            for (crtc, surface) in &device.surfaces {
                if daemon.drew_output(u32::from(*crtc)) {
                    self.wayland.redraw_requested.region(surface.rectangle);
                }
            }
        }
        let timer = device
            .world_wakes
            .output_gone(output_id, crate::clock::behaviour());
        self.set_world_timer(node, timer);
    }

    /// Arms, replaces or cancels the one timer `node`'s world module waits on.
    pub(super) fn set_world_timer(&mut self, node: DrmNode, change: WakeTimer) {
        let Some(device) = self.devices.get_mut(&node) else {
            return;
        };
        if change == WakeTimer::Keep {
            return;
        }
        if let Some(token) = device.world_wake_timer.take() {
            self.loop_handle.remove(token);
        }
        let WakeTimer::Arm(due) = change else {
            return;
        };
        let armed =
            self.loop_handle
                .insert_source(Timer::from_duration(due), move |_, _, runtime| {
                    runtime.world_wakes(node);
                    TimeoutAction::Drop
                });
        match armed {
            Ok(token) => device.world_wake_timer = Some(token),
            Err(error) => {
                // Nothing waits, so the next answer arms it anew.
                device.world_wakes.fired();
                error!(
                    event = "world_wake_timer_failed",
                    ?node,
                    %error,
                    "a theme's world waits for other damage to go on"
                );
            }
        }
    }

    /// Cancels the timer of a device whose daemon runs no world any more: it
    /// failed, was replaced or stopped, or its theme brings none.
    pub(super) fn settle_world_wakes(&mut self, node: DrmNode) {
        let runs_world = self.devices.get(&node).is_some_and(|device| {
            device
                .render_daemon()
                .is_some_and(|daemon| daemon.runs_world())
        });
        if !runs_world {
            self.cancel_world_wakes(node);
        }
    }

    fn cancel_world_wakes(&mut self, node: DrmNode) {
        if let Some(device) = self.devices.get_mut(&node) {
            let timer = device.world_wakes.clear();
            self.set_world_timer(node, timer);
        }
    }

    /// The session gives up its displays and devices: no world waits for a
    /// frame that cannot come, nor keeps a button whose release nobody sees.
    pub(super) fn suspend_worlds(&mut self) {
        self.withhold_world_pointer();
        for node in self.devices.keys().copied().collect::<Vec<_>>() {
            self.cancel_world_wakes(node);
        }
    }

    pub(super) fn withhold_world_pointer(&mut self) {
        for daemon in self.world_daemons() {
            daemon.world_mut().withhold_pointer();
        }
    }

    /// The moment a world module asked for came: one frame of the displays the
    /// daemon draws steps it, and its answer says when it next wants one.
    fn world_wakes(&mut self, node: DrmNode) {
        let Some(device) = self.devices.get_mut(&node) else {
            return;
        };
        device.world_wake_timer = None;
        device.world_wakes.fired();
        self.damage_world_displays(|device| device == node);
        self.draw_damaged_outputs();
    }

    /// Draws every display a world module's daemon draws, so what it was told
    /// since steps it.
    pub(super) fn redraw_worlds(&mut self) {
        self.damage_world_displays(|_| true);
        self.draw_damaged_outputs();
    }

    fn damage_world_displays(&mut self, of: impl Fn(DrmNode) -> bool) {
        for (node, device) in &mut self.devices {
            let Some(daemon) = device
                .render_daemon
                .as_ref()
                .filter(|daemon| daemon.runs_world() && of(*node))
            else {
                continue;
            };
            for (crtc, surface) in &mut device.surfaces {
                if daemon.drew_output(u32::from(*crtc)) {
                    surface.flip.damaged();
                }
            }
        }
        #[cfg(test)]
        if let Some(daemon) = self.virtual_world.as_ref().filter(|d| d.runs_world()) {
            if daemon.drew_output(VIRTUAL_WORLD_OUTPUT) {
                for surface in self.virtual_outputs.values_mut() {
                    surface.flip.damaged();
                }
            }
        }
    }

    fn world_daemons(
        &mut self,
    ) -> impl Iterator<Item = &mut rendering::daemon_host::RenderDaemonHost> {
        let daemons = self
            .devices
            .values_mut()
            .filter_map(DeviceRuntime::render_daemon_mut);
        #[cfg(test)]
        let daemons = daemons.chain(self.virtual_world.as_mut());
        daemons.filter(|daemon| daemon.runs_world())
    }

    /// Whether a world module may learn that the pointer is at `position`:
    /// only over a display the render daemon draws, whose own protections
    /// (the on-screen keyboard's among them) then cover what is shown there.
    fn world_may_follow_pointer(&self, position: crate::model::Point) -> bool {
        let drawn = self.devices.values().any(|device| {
            device.render_daemon().is_some_and(|daemon| {
                daemon.runs_world()
                    && device.surfaces.iter().any(|(crtc, surface)| {
                        surface.rectangle.contains(position) && daemon.drew_output(u32::from(*crtc))
                    })
            })
        });
        #[cfg(test)]
        let drawn = drawn
            || self.virtual_world.as_ref().is_some_and(|daemon| {
                daemon.runs_world() && daemon.drew_output(VIRTUAL_WORLD_OUTPUT)
            });
        drawn && !self.withholds_world_pointer()
    }

    pub(super) fn note_world_pointer_motion(&mut self, position: crate::model::Point) {
        if self.world_daemons().next().is_none() || !self.world_may_follow_pointer(position) {
            return;
        }
        let at = world_clock_ms();
        for daemon in self.world_daemons() {
            daemon.world_mut().pointer_moved(world_point(position), at);
        }
    }

    /// Answers whether a world module was told, and so owes a frame: unlike
    /// motion, a click redraws no display by itself.
    pub(super) fn note_world_pointer_button(
        &mut self,
        button: u32,
        pressed: bool,
        position: crate::model::Point,
    ) -> bool {
        if self.world_daemons().next().is_none() {
            return false;
        }
        if self.withholds_world_pointer() {
            // Not even that a button came up, or when: the world lets go of
            // what it holds once the pointer is its to follow again.
            self.withhold_world_pointer();
            return false;
        }
        if pressed && !self.world_may_follow_pointer(position) {
            return false;
        }
        let at = world_clock_ms();
        let mut told = false;
        for daemon in self.world_daemons() {
            let world = daemon.world_mut();
            told |= if pressed {
                world.pointer_pressed(button, world_point(position), at)
            } else {
                world.pointer_released(button, at)
            };
        }
        told
    }
}

fn theme_voices(voices: &[WireSynthVoice]) -> Vec<ThemeSynthVoice> {
    voices
        .iter()
        .take(MAX_THEME_SYNTH_VOICES)
        .map(|voice| ThemeSynthVoice {
            waveform: voice.waveform,
            frequency_hz: voice.frequency_hz,
            duration_ms: voice.duration_ms,
            gain: voice.gain,
            attack_ms: voice.attack_ms,
            decay_ms: voice.decay_ms,
            brightness: voice.brightness,
            pan: voice.pan,
        })
        .collect()
}
