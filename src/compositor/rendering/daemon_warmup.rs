//! Starting and warming a render daemon away from the broker's event loop.
//!
//! Launching `seeddesk-renderer`, its `RendererHello -> RendererReady`
//! (device creation and the FP16 probe) and the replay of every live output,
//! colour, client buffer and theme can take seconds. The
//! broker's loop draws every display, moves the cursor and reads input
//! meanwhile, so all of it runs on a worker thread of its own: the loop takes
//! an owned [`ReplayItem`] copy of what to replay, descriptors duplicated,
//! hands it to [`spawn`], and learns the [`WarmupOutcome`] when the thread
//! ends and wakes it. What changes on the loop while a round runs is named by
//! a [`ReplayKey`] and replayed by a further round, so the daemon only takes
//! over once it holds exactly what the broker holds.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::{
    recv_reply_bounded, recv_reply_with_minor, send_configure_output, send_output_color,
    send_register_client_buffer, send_source_color, ClientBufferSendOutcome, ColorSendError,
    ConfigureOutputOutcome, DaemonCapabilities, DaemonInstance, DaemonLauncher, OutputColorState,
    RefusedReplay, RenderDaemonConfig, SourceColorState, ThemeBundleKey, TrackedClientBuffer,
    TrackedThemeBundle,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::renderer_protocol::{
    RendererMessage, SwapchainSlotDesc, RENDERER_PROTOCOL_MAJOR, RENDERER_PROTOCOL_MINOR,
    RENDERER_WORLD_VM_MINOR,
};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use tracing::warn;

/// Variant order defines replay order: output swapchains before their colors, theme last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ReplayKey {
    Output(u32),
    OutputColor(u32),
    Viewport(u32),
    SourceColor(u64),
    ClientBuffer(u64),
    Theme,
}

/// One output swapchain as a round replays it, its slot descriptors
/// duplicated so the loop may replace or drop its own copy meanwhile.
#[derive(Debug)]
pub(super) struct OutputReplay {
    pub(super) output_id: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) refresh_mhz: u32,
    pub(super) scale_percent: u16,
    pub(super) slots: Vec<SwapchainSlotDesc>,
    pub(super) fds: Vec<OwnedFd>,
    pub(super) color: Option<OutputColorState>,
}

#[derive(Debug)]
pub(super) enum ReplayItem {
    Output(OutputReplay),
    /// The output went away while a round that configured it ran.
    DropOutput(u32),
    OutputColor(u32, OutputColorState),
    Viewport(u32, (f32, f32, u16)),
    SourceColor(u64, SourceColorState),
    DropSourceColor(u64),
    ClientBuffer(u64, TrackedClientBuffer),
    ReleaseClientBuffer(u64),
    Theme(TrackedThemeBundle),
}

/// What one warmup round is handed: the daemon it continues (or none, to
/// launch `binary` and greet it) and the items to replay into it.
pub(super) struct WarmupRequest {
    pub(super) launcher: Arc<Mutex<Box<dyn DaemonLauncher>>>,
    pub(super) config: RenderDaemonConfig,
    pub(super) binary: PathBuf,
    pub(super) instance: Option<DaemonInstance>,
    pub(super) items: Vec<ReplayItem>,
}

pub(super) struct WarmupOutcome {
    /// The warmed daemon, answering a final `Ping` after every item.
    pub(super) result: Result<DaemonInstance>,
    /// The non-`Clear` theme bundle this round sent, if any.
    pub(super) theme_sent: Option<ThemeBundleKey>,
    /// Whether the round failed after sending that bundle, so the daemon
    /// died or hung taking it.
    pub(super) failed_after_theme: bool,
}

/// Starts one warmup round on a thread of its own and calls `wake` once it
/// has ended, so the loop can take its [`WarmupOutcome`] without waiting.
pub(super) fn spawn(
    request: WarmupRequest,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
) -> std::io::Result<seeddesk_wait::Thread<WarmupOutcome>> {
    seeddesk_wait::spawn(
        std::thread::Builder::new().name("seeddesk-renderer-warmup".to_owned()),
        move || {
            let outcome = run(request);
            if let Some(wake) = wake {
                wake();
            }
            outcome
        },
    )
}

fn run(request: WarmupRequest) -> WarmupOutcome {
    let WarmupRequest {
        launcher,
        config,
        binary,
        instance,
        items,
    } = request;
    let mut theme_sent = None;
    let mut instance = match instance {
        Some(instance) => instance,
        None => match launch_and_greet(&launcher, &config, binary) {
            Ok(instance) => instance,
            Err(err) => {
                return WarmupOutcome {
                    result: Err(err),
                    theme_sent,
                    failed_after_theme: false,
                }
            }
        },
    };
    let replayed = replay(&mut instance, &config, items, &mut theme_sent)
        .and_then(|()| ping(&mut instance, &config));
    let failed_after_theme = replayed.is_err() && theme_sent.is_some();
    WarmupOutcome {
        result: replayed.map(|()| instance),
        theme_sent,
        failed_after_theme,
    }
}

/// Launches `binary` and completes `RendererHello -> RendererReady`,
/// checking the FP16 linear probe when colour management needs it.
fn launch_and_greet(
    launcher: &Mutex<Box<dyn DaemonLauncher>>,
    config: &RenderDaemonConfig,
    binary: PathBuf,
) -> Result<DaemonInstance> {
    let conn = launcher
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .launch(&binary, config.forced_tier)?;
    let mut instance = DaemonInstance::new(binary, conn);
    let hello_seq = instance.alloc_seq();
    instance.conn.endpoint.send_message(
        hello_seq,
        &RendererMessage::RendererHello {
            protocol_major: RENDERER_PROTOCOL_MAJOR,
            protocol_minor: RENDERER_PROTOCOL_MINOR,
            preferred_transport: config.preferred_transport,
            allow_software_vulkan: config.allow_software_vulkan,
            color_managed: config.color_managed,
        },
        &[],
    )?;
    // Armed once the request is sent: a send waiting for room has its own bound.
    let answer = config.warmup_watchdog.arm();
    let (protocol_minor, reply_seq, reply_msg, mut reply_fds) =
        recv_reply_with_minor(&instance.conn.endpoint, &answer)
            .map_err(|reason| anyhow::anyhow!("RendererHello failed: {reason:?}"))?;
    ensure!(
        reply_seq == hello_seq,
        "RendererReady seq mismatch: expected {hello_seq}, got {reply_seq}"
    );
    let capabilities = match reply_msg {
        RendererMessage::RendererReady {
            backend,
            transport,
            device_identity,
            fp16_linear_verified,
            importable_formats,
            build_id,
        } => DaemonCapabilities {
            backend,
            transport,
            device_identity,
            fp16_linear_verified,
            importable_formats,
            build_id,
        },
        other => bail!("expected RendererReady during daemon warmup, got {other:?}"),
    };
    if reply_fds.len() == 1 {
        instance.frame_wake = reply_fds.pop();
    }
    instance.ring_answered(hello_seq);
    if config.color_managed {
        ensure!(
            capabilities.fp16_linear_verified,
            "candidate render daemon failed required RGBA16F linear precision verification"
        );
    }
    instance.capabilities = capabilities;
    instance.protocol_minor = protocol_minor;
    Ok(instance)
}

fn replay(
    instance: &mut DaemonInstance,
    config: &RenderDaemonConfig,
    items: Vec<ReplayItem>,
    theme_sent: &mut Option<ThemeBundleKey>,
) -> Result<()> {
    let colour = |result: std::result::Result<(), ColorSendError>| {
        result.map_err(ColorSendError::into_anyhow)
    };
    for item in items {
        match item {
            ReplayItem::Output(output) => {
                let fds: Vec<BorrowedFd<'_>> = output.fds.iter().map(AsFd::as_fd).collect();
                let slot_count = output.slots.len();
                if let ConfigureOutputOutcome::Refused(reason) = send_configure_output(
                    instance,
                    output.output_id,
                    (output.width, output.height),
                    output.refresh_mhz,
                    output.scale_percent,
                    output.slots,
                    &fds,
                    slot_count,
                    config.warmup_watchdog,
                )? {
                    bail!(
                        "the render daemon refused the swapchain of output {}: {reason}",
                        output.output_id
                    );
                }
                if let Some(color) = &output.color {
                    colour(send_output_color(
                        instance,
                        output.output_id,
                        color,
                        config.warmup_watchdog,
                    ))?;
                }
            }
            ReplayItem::DropOutput(output_id) => {
                if instance.protocol_minor >= RENDERER_WORLD_VM_MINOR {
                    let seq = instance.alloc_seq();
                    instance.conn.endpoint.send_message(
                        seq,
                        &RendererMessage::DropOutput { output_id },
                        &[],
                    )?;
                }
            }
            ReplayItem::OutputColor(output_id, color) => {
                colour(send_output_color(
                    instance,
                    output_id,
                    &color,
                    config.warmup_watchdog,
                ))?;
            }
            ReplayItem::Viewport(output_id, (origin_x, origin_y, scale_percent)) => {
                let seq = instance.alloc_seq();
                instance.conn.endpoint.send_message(
                    seq,
                    &RendererMessage::SetOutputViewport {
                        output_id,
                        origin_x,
                        origin_y,
                        scale_percent,
                    },
                    &[],
                )?;
            }
            ReplayItem::SourceColor(description_id, color) => {
                colour(send_source_color(
                    instance,
                    description_id,
                    &color,
                    config.warmup_watchdog,
                ))?;
            }
            ReplayItem::DropSourceColor(description_id) => {
                let seq = instance.alloc_seq();
                instance.conn.endpoint.send_message(
                    seq,
                    &RendererMessage::DropSourceColorDescription { description_id },
                    &[],
                )?;
            }
            ReplayItem::ClientBuffer(buffer_id, buffer) => {
                match send_register_client_buffer(
                    instance,
                    buffer_id,
                    &buffer,
                    // Nothing it holds is what the damage counts from.
                    None,
                    config.warmup_watchdog,
                )? {
                    // A daemon that has drawn nothing yet reads nothing.
                    ClientBufferSendOutcome::Accepted { .. } => {}
                    // The broker draws the displays showing it, as for a
                    // buffer this daemon refuses later; the warmup goes on.
                    ClientBufferSendOutcome::Refused(reason) => {
                        warn!(
                            event = "render_daemon_warmup_client_buffer_refused",
                            buffer_id,
                            %reason,
                            "the warming render daemon cannot import a window's buffer; the broker draws the displays showing it"
                        );
                        instance.refused_replays.push(RefusedReplay {
                            buffer_id,
                            refusal_key: buffer.refusal_key,
                            reason,
                        });
                    }
                }
            }
            ReplayItem::ReleaseClientBuffer(buffer_id) => {
                let seq = instance.alloc_seq();
                instance.conn.endpoint.send_message(
                    seq,
                    &RendererMessage::ReleaseClientBuffer { buffer_id },
                    &[],
                )?;
            }
            ReplayItem::Theme(theme) => {
                // Prepared before the daemon takes over, rather than drawn
                // without for its first frames.
                let seq = instance.alloc_seq();
                instance.conn.endpoint.send_message(
                    seq,
                    &theme.message_for(instance.protocol_minor),
                    &[],
                )?;
                *theme_sent = theme.key_for(instance.protocol_minor);
            }
        }
    }
    Ok(())
}

/// The final `Ping`: the daemon handled every item before it answers.
fn ping(instance: &mut DaemonInstance, config: &RenderDaemonConfig) -> Result<()> {
    let ping_seq = instance.alloc_seq();
    let nonce = 0x5EED_0000_0000_0000u64 | ping_seq;
    instance
        .conn
        .endpoint
        .send_message(ping_seq, &RendererMessage::Ping { nonce }, &[])?;
    // Armed once the request is sent: a send waiting for room has its own bound.
    let answer = config.warmup_watchdog.arm();
    let (pong_seq, pong_msg, _) = recv_reply_bounded(&instance.conn.endpoint, &answer)
        .map_err(|reason| anyhow::anyhow!("warmup Ping failed: {reason:?}"))?;
    ensure!(
        pong_seq == ping_seq && pong_msg == RendererMessage::Pong { nonce },
        "warmup Pong mismatch: expected seq={ping_seq} nonce={nonce:#x}, got seq={pong_seq} msg={pong_msg:?}"
    );
    instance.ring_answered(ping_seq);
    Ok(())
}

pub(super) fn duplicate_fds(fds: &[BorrowedFd<'_>]) -> Result<Vec<OwnedFd>> {
    fds.iter()
        .map(|fd| {
            fd.try_clone_to_owned()
                .context("duplicate a descriptor for render daemon warmup")
        })
        .collect()
}
