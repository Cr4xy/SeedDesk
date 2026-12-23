//! Hot-reloadable render daemon library exposing Tier 2 Vulkan DMA-BUF/sync_file import, the
//! broker<->renderer server, and SCHED_OTHER (nice = +10) shader-worker throttling.

pub mod dmabuf_vulkan;
pub mod frame_timing;
pub mod host_memory;
pub mod server;
mod shm_upload;
pub mod theme_child;
mod window_chrome;
mod world_vm;

use std::ffi::OsString;
use std::io::{self, Write};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::build_identity::build_id;
use seeddesk_core::realtime::{
    demote_background_worker, promote_current_thread, DemotionOutcome, PromotionOutcome,
    RealtimeRole,
};
use seeddesk_core::renderer_protocol::{
    RendererBackendKind, SealedMemfd, SeqpacketEndpoint, MAX_RENDERER_MESSAGE_BYTES,
    MAX_RENDERER_MESSAGE_FDS, RENDERER_BUNDLE_ENTRY, RENDERER_PROTOCOL_MAJOR,
    RENDERER_PROTOCOL_MINOR, RENDER_TIER_FLAG, SCENE_RING_BYTES,
};
use seeddesk_render::wgsl::{DiskShaderCache, ShaderCompileWorkerConfig};
use seeddesk_render::RenderTier;
use serde::{Deserialize, Serialize};

pub use dmabuf_vulkan::{
    drm_fourcc, drm_fourcc_info, drm_fourcc_to_formats, probe_vulkan_dmabuf, DmaBufImportDesc,
    DrmFourccInfo, ImportedDmaBufTexture, ProbedModifier, VulkanDmaBufCapabilities,
    VulkanDmaBufContext, VulkanDmaBufProbe,
};
pub use server::{
    frame_budget_us_from_refresh_mhz, write_rgba8_strided, RendererServer, RendererServerConfig,
};

/// Static compile-time manifest emitted by `seeddesk-renderer --seeddesk-manifest`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RendererManifest {
    pub bundle_entry: String,
    pub build_id: String,
    pub protocol_major: u16,
    pub protocol_minor: u16,
    pub max_message_bytes: usize,
    pub max_message_fds: usize,
    pub scene_ring_bytes: usize,
}

impl RendererManifest {
    #[must_use]
    pub fn current() -> Self {
        Self {
            bundle_entry: RENDERER_BUNDLE_ENTRY.to_owned(),
            build_id: build_id().to_owned(),
            protocol_major: RENDERER_PROTOCOL_MAJOR,
            protocol_minor: RENDERER_PROTOCOL_MINOR,
            max_message_bytes: MAX_RENDERER_MESSAGE_BYTES,
            max_message_fds: MAX_RENDERER_MESSAGE_FDS,
            scene_ring_bytes: SCENE_RING_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliAction {
    PrintBuildId,
    PrintManifest,
    /// Prepares a repository theme's materials and emblems as a child of
    /// the render daemon ([`theme_child`]): the request on standard input,
    /// the answer into descriptor `answer_fd`.
    PrepareTheme {
        answer_fd: RawFd,
    },
    Serve {
        renderer_fd: RawFd,
        ring_fd: Option<RawFd>,
        /// The one tier to run, from `--seeddesk-render-tier`: no ladder
        /// below it, and a tier that cannot start fails the daemon. `None`
        /// walks [`RenderTier::LADDER`].
        forced_tier: Option<RenderTier>,
    },
}

#[must_use]
pub fn render_tier_of(kind: RendererBackendKind) -> RenderTier {
    match kind {
        RendererBackendKind::Vulkan => RenderTier::Vulkan,
        RendererBackendKind::Gles3 => RenderTier::Gles3,
        RendererBackendKind::Cpu => RenderTier::Cpu,
    }
}

/// Parses command-line arguments passed to `seeddesk-renderer` (excluding `argv[0]`).
pub fn parse_cli_args<I>(args: I) -> Result<CliAction>
where
    I: IntoIterator<Item = OsString>,
{
    let items: Vec<String> = args
        .into_iter()
        .map(|a| {
            a.into_string()
                .map_err(|_| anyhow::anyhow!("seeddesk-renderer argument is not valid UTF-8"))
        })
        .collect::<Result<_>>()?;

    match items.as_slice() {
        [arg] if arg == "--seeddesk-build-id" => return Ok(CliAction::PrintBuildId),
        [arg] if arg == "--seeddesk-manifest" => return Ok(CliAction::PrintManifest),
        [arg, fd] if arg == theme_child::PREPARE_THEME_ARGUMENT => {
            let answer_fd: RawFd = fd
                .parse()
                .with_context(|| format!("invalid {arg} value {fd:?}"))?;
            ensure!(answer_fd >= 3, "{arg} must be >= 3, got {answer_fd}");
            return Ok(CliAction::PrepareTheme { answer_fd });
        }
        _ => {}
    }

    let mut renderer_fd: Option<RawFd> = None;
    let mut ring_fd: Option<RawFd> = None;
    let mut forced_tier: Option<RenderTier> = None;
    let mut idx = 0;
    while idx < items.len() {
        match items[idx].as_str() {
            "--seeddesk-renderer-fd" => {
                idx += 1;
                let value = items
                    .get(idx)
                    .context("--seeddesk-renderer-fd requires a file descriptor number")?;
                let fd: RawFd = value
                    .parse()
                    .with_context(|| format!("invalid --seeddesk-renderer-fd value {value:?}"))?;
                ensure!(fd >= 3, "--seeddesk-renderer-fd must be >= 3, got {fd}");
                ensure!(
                    renderer_fd.is_none(),
                    "--seeddesk-renderer-fd may only be specified once"
                );
                renderer_fd = Some(fd);
            }
            "--seeddesk-ring-fd" => {
                idx += 1;
                let value = items
                    .get(idx)
                    .context("--seeddesk-ring-fd requires a file descriptor number")?;
                let fd: RawFd = value
                    .parse()
                    .with_context(|| format!("invalid --seeddesk-ring-fd value {value:?}"))?;
                ensure!(fd >= 3, "--seeddesk-ring-fd must be >= 3, got {fd}");
                ensure!(
                    ring_fd.is_none(),
                    "--seeddesk-ring-fd may only be specified once"
                );
                ring_fd = Some(fd);
            }
            flag if flag == RENDER_TIER_FLAG => {
                idx += 1;
                let value = items
                    .get(idx)
                    .with_context(|| format!("{RENDER_TIER_FLAG} requires vulkan, gles or cpu"))?;
                let kind = RendererBackendKind::from_word(value).with_context(|| {
                    format!(
                        "invalid {RENDER_TIER_FLAG} value {value:?}; expected vulkan, gles or cpu"
                    )
                })?;
                ensure!(
                    forced_tier.is_none(),
                    "{RENDER_TIER_FLAG} may only be specified once"
                );
                forced_tier = Some(render_tier_of(kind));
            }
            other => {
                bail!(
                    "seeddesk-renderer accepts only --seeddesk-build-id, --seeddesk-manifest, \
                     --seeddesk-renderer-fd <fd>, --seeddesk-ring-fd <fd>, and \
                     {RENDER_TIER_FLAG} <vulkan|gles|cpu>; got {other:?}"
                );
            }
        }
        idx += 1;
    }

    let renderer_fd = renderer_fd
        .ok_or_else(|| anyhow::anyhow!("seeddesk-renderer requires --seeddesk-renderer-fd <fd>"))?;
    if let Some(rfd) = ring_fd {
        ensure!(
            rfd != renderer_fd,
            "--seeddesk-renderer-fd and --seeddesk-ring-fd must be distinct descriptors"
        );
    }

    Ok(CliAction::Serve {
        renderer_fd,
        ring_fd,
        forced_tier,
    })
}

/// Demotes the calling shader-compile worker to SCHED_OTHER, nice = +10 via
/// seeddesk_core::realtime::demote_background_worker so compilation never contends with
/// frame-critical presentation threads (docs/agents/reference/RENDER_ENGINE.md §4).
pub fn apply_shader_worker_priority() {
    match demote_background_worker() {
        DemotionOutcome::Demoted {
            nice,
            reset_from_realtime,
        } => {
            tracing::debug!(
                event = "shader_worker_demoted",
                nice,
                reset_from_realtime,
                "demoted shader compilation worker thread"
            );
        }
        DemotionOutcome::Unchanged { reason } => {
            tracing::debug!(
                event = "shader_worker_priority_unchanged",
                reason,
                "shader compilation worker thread priority left unchanged"
            );
        }
    }
}

/// Promotes the `seeddesk-renderer` frame-submit thread via `rtkit`
/// ([`RealtimeRole::RendererSubmitThread`]), falling back safely when `rtkit`
/// is unavailable and logging one structured `tracing::info!` record.
#[must_use]
pub fn promote_renderer_submit_thread() -> PromotionOutcome {
    let role = RealtimeRole::RendererSubmitThread;
    let outcome = promote_current_thread(role);
    match outcome {
        PromotionOutcome::Realtime {
            priority,
            rttime_us,
        } => {
            tracing::info!(
                event = "thread_realtime_promoted",
                role = role.name(),
                priority,
                rttime_us,
                "promoted renderer submit thread to realtime scheduling"
            );
        }
        PromotionOutcome::HighPriority { nice } => {
            tracing::info!(
                event = "thread_high_priority_fallback",
                role = role.name(),
                nice,
                "applied high-priority nice fallback to renderer submit thread"
            );
        }
        PromotionOutcome::Unchanged { reason } => {
            tracing::info!(
                event = "thread_priority_unchanged",
                role = role.name(),
                reason,
                "left renderer submit thread scheduling unchanged"
            );
        }
    }
    outcome
}

#[must_use]
pub fn shader_compile_worker_config(
    disk_cache: Option<Arc<DiskShaderCache>>,
) -> ShaderCompileWorkerConfig {
    ShaderCompileWorkerConfig {
        disk_cache,
        on_thread_start: Some(Arc::new(apply_shader_worker_priority)),
        ..ShaderCompileWorkerConfig::default()
    }
}

/// Raises the daemon's FD limit above the login soft limit (needed to hold every window's buffers);
/// the only child it spawns (theme_child) restores the login soft limit via
/// descriptor_limit::for_child.
fn raise_descriptor_limit() {
    if let Err(error) = seeddesk_core::descriptor_limit::raise_for_broker() {
        tracing::warn!(event = "renderer_descriptor_limit_unchanged", %error);
    }
}

pub fn run_cli<I>(args: I) -> Result<()>
where
    I: IntoIterator<Item = OsString>,
{
    match parse_cli_args(args)? {
        CliAction::PrintBuildId => {
            println!("{}", build_id());
            Ok(())
        }
        CliAction::PrepareTheme { answer_fd } => theme_child::serve(answer_fd),
        CliAction::PrintManifest => {
            let manifest = RendererManifest::current();
            let mut encoded = serde_json::to_vec(&manifest)
                .context("serialize compile-time renderer manifest")?;
            encoded.push(b'\n');
            ensure!(
                encoded.len() <= MAX_RENDERER_MESSAGE_BYTES,
                "renderer manifest exceeds protocol message limit"
            );
            io::stdout()
                .lock()
                .write_all(&encoded)
                .context("write renderer manifest")?;
            Ok(())
        }
        CliAction::Serve {
            renderer_fd,
            ring_fd,
            forced_tier,
        } => {
            let _ = tracing_subscriber::fmt()
                .json()
                .with_writer(io::stderr)
                .try_init();
            raise_descriptor_limit();

            // SAFETY: The launching broker inherited `renderer_fd` exclusively for this
            // process; `SeqpacketEndpoint::from_owned_fd` validates `SO_TYPE == SOCK_SEQPACKET`
            // and applies `O_NONBLOCK | FD_CLOEXEC`.
            let owned_socket = unsafe { OwnedFd::from_raw_fd(renderer_fd) };
            let endpoint = SeqpacketEndpoint::from_owned_fd(owned_socket)
                .context("adopt --seeddesk-renderer-fd")?;

            let ring = match ring_fd {
                Some(fd) => {
                    // SAFETY: The launching broker inherited `ring_fd` exclusively for this
                    // process; `SealedMemfd::map_fd` validates size >= `SCENE_RING_BYTES`.
                    let owned_ring = unsafe { OwnedFd::from_raw_fd(fd) };
                    Some(
                        SealedMemfd::map_fd(owned_ring, SCENE_RING_BYTES)
                            .context("adopt --seeddesk-ring-fd")?,
                    )
                }
                None => None,
            };

            let config = RendererServerConfig {
                forced_tier,
                ..RendererServerConfig::for_daemon()
            };
            let mut server = RendererServer::new(config, ring)?;
            server.run(&endpoint)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    /// Each test has a process of its own, so setting this is its own affair.
    #[test]
    fn the_daemon_raises_the_login_soft_limit_it_was_started_with() {
        let read = || {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: getrlimit fills exactly this structure.
            assert_eq!(
                unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
                0
            );
            limit
        };
        let mut limit = read();
        let hard = limit.rlim_max;
        assert!(hard > 1024, "this check needs room; the limit is {hard}");
        limit.rlim_cur = 1024;
        // SAFETY: setrlimit reads exactly this structure.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);

        raise_descriptor_limit();

        assert_eq!(read().rlim_cur, hard.min(65_536));
    }

    #[test]
    fn cli_parser_accepts_probe_and_daemon_flags_and_rejects_invalid_inputs() {
        assert_eq!(
            parse_cli_args(os_args(&["--seeddesk-build-id"])).unwrap(),
            CliAction::PrintBuildId
        );
        assert_eq!(
            parse_cli_args(os_args(&["--seeddesk-manifest"])).unwrap(),
            CliAction::PrintManifest
        );
        assert_eq!(
            parse_cli_args(os_args(&[
                "--seeddesk-renderer-fd",
                "7",
                "--seeddesk-ring-fd",
                "8",
            ]))
            .unwrap(),
            CliAction::Serve {
                renderer_fd: 7,
                ring_fd: Some(8),
                forced_tier: None,
            }
        );
        assert_eq!(
            parse_cli_args(os_args(&["--seeddesk-renderer-fd", "5"])).unwrap(),
            CliAction::Serve {
                renderer_fd: 5,
                ring_fd: None,
                forced_tier: None,
            }
        );

        // Reject missing mandatory renderer FD, stdio FDs, duplicate FDs, and unknown flags.
        assert!(parse_cli_args(os_args(&[])).is_err());
        assert!(parse_cli_args(os_args(&["--seeddesk-renderer-fd", "2"])).is_err());
        assert!(parse_cli_args(os_args(&[
            "--seeddesk-renderer-fd",
            "7",
            "--seeddesk-ring-fd",
            "7",
        ]))
        .is_err());
        assert!(parse_cli_args(os_args(&["--unknown"])).is_err());
    }

    #[test]
    fn cli_parser_forces_the_tier_the_broker_names() {
        for (word, tier) in [
            ("vulkan", RenderTier::Vulkan),
            ("gles", RenderTier::Gles3),
            ("cpu", RenderTier::Cpu),
        ] {
            assert_eq!(
                parse_cli_args(os_args(&[
                    "--seeddesk-renderer-fd",
                    "7",
                    "--seeddesk-ring-fd",
                    "8",
                    RENDER_TIER_FLAG,
                    word,
                ]))
                .unwrap(),
                CliAction::Serve {
                    renderer_fd: 7,
                    ring_fd: Some(8),
                    forced_tier: Some(tier),
                },
                "{word}"
            );
        }
        for kind in RendererBackendKind::ALL {
            let CliAction::Serve { forced_tier, .. } = parse_cli_args(os_args(&[
                "--seeddesk-renderer-fd",
                "7",
                RENDER_TIER_FLAG,
                kind.word(),
            ]))
            .unwrap() else {
                panic!("a daemon launch serves");
            };
            assert_eq!(forced_tier, Some(render_tier_of(kind)));
        }
        // An unknown, missing or repeated tier refuses to start rather
        // than guess one.
        for args in [
            &["--seeddesk-renderer-fd", "7", RENDER_TIER_FLAG, "auto"][..],
            &["--seeddesk-renderer-fd", "7", RENDER_TIER_FLAG, "broker"][..],
            &["--seeddesk-renderer-fd", "7", RENDER_TIER_FLAG, "GLES"][..],
            &["--seeddesk-renderer-fd", "7", RENDER_TIER_FLAG][..],
            &[
                "--seeddesk-renderer-fd",
                "7",
                RENDER_TIER_FLAG,
                "cpu",
                RENDER_TIER_FLAG,
                "gles",
            ][..],
        ] {
            assert!(parse_cli_args(os_args(args)).is_err(), "{args:?}");
        }
    }

    #[test]
    fn renderer_manifest_matches_protocol_constants() {
        let manifest = RendererManifest::current();
        assert_eq!(manifest.bundle_entry, RENDERER_BUNDLE_ENTRY);
        assert_eq!(manifest.protocol_major, RENDERER_PROTOCOL_MAJOR);
        assert_eq!(manifest.protocol_minor, RENDERER_PROTOCOL_MINOR);
        assert_eq!(manifest.max_message_bytes, MAX_RENDERER_MESSAGE_BYTES);
        assert_eq!(manifest.max_message_fds, MAX_RENDERER_MESSAGE_FDS);
        assert_eq!(manifest.scene_ring_bytes, SCENE_RING_BYTES);
        let json = serde_json::to_string(&manifest).unwrap();
        let round_trip: RendererManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(round_trip, manifest);
    }

    #[test]
    fn shader_compile_worker_applies_nice_10_hook() {
        let cfg = shader_compile_worker_config(None);
        assert!(cfg.on_thread_start.is_some());
        let worker = seeddesk_render::wgsl::ShaderCompileWorker::new(cfg).unwrap();
        let req = seeddesk_render::wgsl::CompileRequest::built_in(
            "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 0.0, 0.0, 1.0); }",
        );
        let compiled = worker.compile_async(req).wait().unwrap();
        assert_eq!(compiled.spirv[0], 0x0723_0203);
    }

    #[test]
    fn daemon_config_enables_submit_thread_promotion_and_default_disables_it() {
        assert!(!RendererServerConfig::default().promote_submit_thread);
        assert!(RendererServerConfig::for_daemon().promote_submit_thread);
        assert!(!RendererServerConfig::default().adapt_quality_to_frame_time);
        assert!(RendererServerConfig::for_daemon().adapt_quality_to_frame_time);
        // The daemon builds pipelines away from its drawing thread, on a
        // build thread demoted as its shader compilation workers are.
        let preparation = RendererServerConfig::for_daemon().pipeline_preparation;
        assert!(preparation.in_background());
        assert!(preparation.thread_start_hook().is_some());
    }

    #[test]
    fn apply_shader_worker_priority_demotes_thread_via_realtime_helper() {
        let handle = std::thread::spawn(|| {
            apply_shader_worker_priority();
            // SAFETY: `sched_getscheduler(0)` queries the calling thread with no pointers.
            let policy = unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
            let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
            let (_, tail) = stat.rsplit_once(')').unwrap();
            let nice: i32 = tail.split_whitespace().nth(16).unwrap().parse().unwrap();
            (policy, nice)
        });
        let (policy, nice) = handle.join().unwrap();
        assert_eq!(policy, libc::SCHED_OTHER);
        assert!(
            nice >= seeddesk_core::realtime::BACKGROUND_WORKER_NICE,
            "expected shader worker nice >= {}, got {nice}",
            seeddesk_core::realtime::BACKGROUND_WORKER_NICE
        );
    }
}
