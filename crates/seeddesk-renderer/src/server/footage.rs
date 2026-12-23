//! The render daemon a footage recording starts for a script with
//! `theme-artwork full` (`docs/agents/reference/FOOTAGE.md`), played by this
//! crate's test executable, which every recording has.
//!
//! It serves the same protocol with the same renderer as the installed
//! daemon, but every frame is whole and follows from what it was asked alone:
//! a frame waits for the theme being prepared, builds each pipeline it draws
//! with, and draws what the theme's module makes for that very frame, and the
//! quality never steps down.

use super::*;
use std::os::fd::{FromRawFd, RawFd};

/// The descriptors inherited from the recorder: the socket's number and the
/// scene ring's.
const SOCKET: &str = "SEEDDESK_FOOTAGE_RENDERER_SOCKET";
const RING: &str = "SEEDDESK_FOOTAGE_RENDERER_RING";

fn inherited(name: &str) -> OwnedFd {
    let number: RawFd = std::env::var(name)
        .unwrap_or_else(|_| panic!("the recorder names a descriptor in {name}"))
        .parse()
        .expect("a descriptor's number");
    assert!(number >= 3, "{name} names standard stream {number}");
    // SAFETY: the recorder opened this descriptor for this process alone.
    unsafe { OwnedFd::from_raw_fd(number) }
}

#[test]
#[ignore = "subprocess entry: the render daemon a footage recording starts"]
fn recorded_daemon() {
    let endpoint = SeqpacketEndpoint::from_owned_fd(inherited(SOCKET)).expect("the socket");
    let ring = SealedMemfd::map_fd(inherited(RING), SCENE_RING_BYTES).expect("the scene ring");
    let mut server = RendererServer::new(
        RendererServerConfig {
            forced_tier: Some(RenderTier::Vulkan),
            pipeline_preparation: PipelinePreparation::OnFirstUse,
            ..RendererServerConfig::default()
        },
        Some(ring),
    )
    .expect("start the recorded render daemon");
    server.theme_module_draws_its_own_frame = true;
    server.world_vm_draws_its_own_frame = true;
    loop {
        match endpoint
            .recv_event(&seeddesk_wait::Forever)
            .expect("the recorder's socket")
        {
            RecvEvent::Message { seq, msg, fds, .. } => {
                if matches!(msg, RendererMessage::SubmitFrame { .. }) {
                    server.wait_for_theme_preparation();
                }
                if !server
                    .handle_message(&endpoint, seq, msg, fds)
                    .expect("serve the recorder")
                {
                    return;
                }
            }
            RecvEvent::PeerClosed => return,
            RecvEvent::TimedOut => {}
        }
    }
}
