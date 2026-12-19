//! A generation reload's side of every graphics device's render daemon.
//!
//! The reload's preparation warms a candidate `seeddesk-renderer` beside
//! each device's daemon ([`start_candidates`]), waits for every candidate
//! ([`candidates_warming`]), and at its commit swaps each warm candidate in
//! on the next vblank ([`stage`]). These steps are written over any set of
//! hosts, keyed as the caller keys its devices, so the decisions are the
//! same with or without a DRM device.

use std::fmt::Debug;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tracing::{info, warn};

use super::RenderDaemonHost;

/// True when `requires_reload(active_build_id)` holds for a running daemon, or when a first daemon
/// or
/// respawn is still warming up and would otherwise run the previous generation's renderer.
pub(in crate::compositor) fn needs_candidate(
    host: &RenderDaemonHost,
    requires_reload: impl Fn(Option<&str>) -> bool,
) -> bool {
    host.daemon_warming() || running_needs_reload(host, requires_reload)
}

pub(in crate::compositor) fn running_needs_reload(
    host: &RenderDaemonHost,
    requires_reload: impl Fn(Option<&str>) -> bool,
) -> bool {
    host.is_running()
        && requires_reload(
            host.active_capabilities()
                .map(|caps| caps.build_id.as_str()),
        )
}

/// Starts warming `candidate` beside every host that [`needs_candidate`].
/// A host whose own warmup still runs queues it, so a reload is never
/// refused for a daemon that is starting or respawning.
pub(in crate::compositor) fn start_candidates<'a, K: Debug>(
    hosts: impl Iterator<Item = (K, &'a mut RenderDaemonHost)>,
    candidate: &Path,
    requires_reload: impl Fn(Option<&str>) -> bool,
) {
    for (key, host) in hosts {
        if !needs_candidate(host, &requires_reload) {
            // An earlier reload's failed candidate must not refuse this one.
            host.forget_candidate_failure();
            continue;
        }
        if let Err(error) = host.begin_candidate_reload(candidate.to_path_buf()) {
            // The commit finds this device without a warm candidate and
            // restarts its host on the new renderer instead.
            warn!(
                event = "generation_render_daemon_warmup_failed",
                device = ?key,
                candidate = %candidate.display(),
                error = %format_args!("{error:#}"),
                "candidate render daemon could not start warming up; keeping active renderer and clients alive"
            );
        }
    }
}

/// Whether any host's candidate is still warming up, or waits to.
pub(in crate::compositor) fn candidates_warming<'a>(
    mut hosts: impl Iterator<Item = &'a RenderDaemonHost>,
) -> bool {
    hosts.any(RenderDaemonHost::candidate_warming)
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::compositor) struct Commit<K> {
    /// Hosts whose warm candidate swaps in on the next vblank.
    pub(in crate::compositor) staged: Vec<K>,
    /// Hosts moved to the new renderer on commit via `RenderDaemonHost::restart_on`: no candidate
    /// warmed
    /// for them, and their daemon is not running or runs another renderer.
    pub(in crate::compositor) restarted: Vec<K>,
}

/// Sorts hosts into [`Commit`] on reload commit; a staged `candidate` swaps in whether or not its
/// host's daemon runs.
/// Only a failed warmup or a staged candidate abandoned after failing a change refuses the reload
/// (caller must abort all candidates).
pub(in crate::compositor) fn stage<'a, K: Debug>(
    hosts: impl Iterator<Item = (K, &'a mut RenderDaemonHost)>,
    candidate: &Path,
    requires_reload: impl Fn(Option<&str>) -> bool,
) -> Result<Commit<K>> {
    let mut commit = Commit {
        staged: Vec::new(),
        restarted: Vec::new(),
    };
    for (key, host) in hosts {
        host.poll_warmup();
        if host.staged_candidate_binary() == Some(candidate) {
            if let Some(caps) = host.staged_candidate_capabilities() {
                info!(
                    event = "generation_render_daemon_staged",
                    device = ?key,
                    build_id = %caps.build_id,
                    backend = ?caps.backend,
                    transport = ?caps.transport,
                    fp16_linear_verified = caps.fp16_linear_verified,
                    "warmed candidate render daemon beside active daemon"
                );
            }
            commit.staged.push(key);
            continue;
        }
        if let Some(error) = host.take_candidate_failure() {
            warn!(
                event = "generation_render_daemon_warmup_failed",
                device = ?key,
                candidate = %candidate.display(),
                error = %format_args!("{error:#}"),
                "candidate render daemon failed warmup; keeping active renderer and clients alive"
            );
            return Err(error)
                .with_context(|| format!("warm candidate render daemon {}", candidate.display()));
        }
        if !host.is_running() || running_needs_reload(host, &requires_reload) {
            commit.restarted.push(key);
        }
    }
    Ok(commit)
}

/// Moves `restarted` devices to `renderer` via [`RenderDaemonHost::restart_on`], keeping displayed
/// swapchain framebuffers until broker frames replace them and updating the loop's frame wake.
/// A generation bringing a renderer clears any earlier give-up, and `!present(renderer)`
/// immediately gives up the renderer just like [`RenderDaemonHost::restart_failed`].
pub(in crate::compositor) fn restart<'a, K: Debug>(
    devices: impl Iterator<Item = (K, &'a mut RenderDaemonHost, &'a mut Option<PathBuf>)>,
    renderer: &Path,
    present: impl Fn(&Path) -> bool,
) {
    let present = present(renderer);
    for (key, host, given_up) in devices {
        // The device gave this very renderer up: it is not tried again until
        // a generation brings another.
        if given_up.as_deref() == Some(renderer) {
            continue;
        }
        *given_up = None;
        if present {
            host.restart_on(renderer.to_path_buf());
        } else {
            host.restart_failed(
                renderer.to_path_buf(),
                anyhow::anyhow!(
                    "the new generation's renderer {} is missing for device {key:?}",
                    renderer.display()
                ),
            );
        }
    }
}

/// Takes `host`'s restart failure if any, recording the failed renderer (never whichever is
/// currently active) in `given_up` until a generation brings another.
/// Warns once naming `key` and returns whether a failure occurred.
pub(in crate::compositor) fn note_restart_failure<K: Debug>(
    key: K,
    host: &mut RenderDaemonHost,
    given_up: &mut Option<PathBuf>,
) -> bool {
    match host.take_restart_failure() {
        Some((renderer, error)) => {
            warn!(
                event = "render_daemon_restart_failed",
                device = ?key,
                renderer = %renderer.display(),
                error = %format_args!("{error:#}"),
                "the new renderer could not start on this device; the broker draws its displays until a generation brings another"
            );
            *given_up = Some(renderer);
            true
        }
        None => false,
    }
}
