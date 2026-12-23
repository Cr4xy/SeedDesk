//! What real graphics cards and their drivers answer, run through the broker's
//! own swapchain decisions: which layouts it agrees on, how it steps past a
//! driver's refusals, and how a display returns once a driver accepts.
//!
//! A profile is the layouts one driver family advertises. Plain memory stands
//! in for the GPU's, so no graphics device is opened.

use super::*;
use Fourcc::{Argb8888 as Argb, Xrgb8888 as Xrgb};

const LINEAR: u64 = 0;
const IMPLICIT: u64 = 0x00ff_ffff_ffff_ffff;

/// `DRM_FORMAT_MOD_NVIDIA_BLOCK_LINEAR_2D` as Turing and later use it.
const fn nvidia(compression: u64, kind: u64, height: u64) -> u64 {
    (3 << 56) | 0x10 | height | (kind << 12) | (2 << 20) | (1 << 22) | (compression << 23)
}
const NV_TALL: u64 = nvidia(0, 6, 5);
const NV_SHORT: u64 = nvidia(0, 6, 4);
const NV_COMPRESSED: u64 = nvidia(1, 8, 4);

/// `AMD_FMT_MOD` for RDNA 2's 64K_R_X tiling, with `dcc` its compression bits.
const fn amd(dcc: u64) -> u64 {
    (2 << 56) | 3 | (27 << 8) | (dcc << 13) | (4 << 21) | (3 << 27)
}
const AMD_TILED: u64 = amd(0);
/// DCC, pipe-aligned, with independent 128-byte blocks: two planes.
const AMD_DCC: u64 = amd(0b1011_0101);
/// The same with a second, displayable metadata plane: three planes.
const AMD_DCC_RETILE: u64 = amd(0b1011_0111);

const INTEL_X: u64 = (1 << 56) | 1;
const INTEL_Y: u64 = (1 << 56) | 2;
const INTEL_RENDER_CCS: u64 = (1 << 56) | 6;
const INTEL_MEDIA_CCS: u64 = (1 << 56) | 7;

/// `(modifier, planes, renderable, sampleable)` of each layout an importing
/// renderer lists, in its own order.
type Layouts = &'static [(u64, u32, bool, Option<bool>)];

struct GpuProfile {
    name: &'static str,
    /// The primary plane's `IN_FORMATS`, most preferred first.
    scanout: &'static [u64],
    renderer: Layouts,
    /// What both sides take, in the plane's order.
    shared: &'static [u64],
}

const PROFILES: [GpuProfile; 3] = [
    GpuProfile {
        name: "NVIDIA",
        scanout: &[NV_TALL, NV_SHORT, LINEAR],
        renderer: &[
            (LINEAR, 1, true, Some(false)),
            (NV_COMPRESSED, 1, true, Some(false)),
            (NV_SHORT, 1, true, Some(true)),
            (NV_TALL, 1, true, Some(true)),
        ],
        shared: &[NV_TALL, NV_SHORT],
    },
    GpuProfile {
        name: "AMD",
        scanout: &[AMD_DCC_RETILE, AMD_DCC, AMD_TILED, LINEAR],
        renderer: &[
            (AMD_TILED, 1, true, Some(true)),
            // Vulkan samples displayable DCC but never renders into it.
            (AMD_DCC_RETILE, 3, false, Some(true)),
            (AMD_DCC, 2, true, Some(true)),
            (LINEAR, 1, true, Some(true)),
        ],
        shared: &[AMD_DCC, AMD_TILED],
    },
    GpuProfile {
        name: "Intel",
        scanout: &[INTEL_MEDIA_CCS, INTEL_RENDER_CCS, INTEL_Y, INTEL_X, LINEAR],
        renderer: &[
            (LINEAR, 1, true, Some(true)),
            (INTEL_X, 1, true, Some(true)),
            (INTEL_Y, 1, true, Some(true)),
            (INTEL_RENDER_CCS, 2, true, Some(true)),
            (INTEL_MEDIA_CCS, 2, false, Some(true)),
        ],
        shared: &[INTEL_RENDER_CCS, INTEL_Y, INTEL_X],
    },
];

fn profile(name: &str) -> &'static GpuProfile {
    PROFILES.iter().find(|gpu| gpu.name == name).unwrap()
}

fn importable(fourccs: &[Fourcc], layouts: Layouts) -> Vec<DrmFormatModifier> {
    fourccs
        .iter()
        .flat_map(|&fourcc| {
            layouts
                .iter()
                .map(
                    move |&(modifier, plane_count, renderable, sampleable)| DrmFormatModifier {
                        fourcc: fourcc as u32,
                        modifier,
                        plane_count,
                        renderable,
                        sampleable,
                    },
                )
        })
        .collect()
}

/// `scanout`'s card showing what `render`'s draws.
fn negotiated(
    scanout: &GpuProfile,
    render: &GpuProfile,
    fourccs: &[Fourcc],
    foreign: bool,
) -> Vec<ScanoutFormatCandidate> {
    let plane = fourccs.iter().flat_map(|&code| {
        scanout
            .scanout
            .iter()
            .map(move |&modifier| smithay::backend::allocator::Format {
                code,
                modifier: Modifier::from(modifier),
            })
    });
    negotiate_scanout_formats(plane, &importable(fourccs, render.renderer), foreign)
}

const WIDTH: u32 = 16;
const HEIGHT: u32 = 8;
const STRIDE: u32 = WIDTH * 4;

/// One buffer as GBM exports it: every plane its own descriptor of one memory.
fn buffer(fourcc: Fourcc, modifier: u64, planes: u32) -> DmaBufSlotBacking {
    sized_buffer((WIDTH, HEIGHT), fourcc, modifier, planes)
}

fn sized_buffer(
    (width, height): (u32, u32),
    fourcc: Fourcc,
    modifier: u64,
    planes: u32,
) -> DmaBufSlotBacking {
    let memory = shm_memfd("profile-buffer", width, height * planes);
    let stride = width * 4;
    DmaBufSlotBacking {
        width,
        height,
        fourcc: fourcc as u32,
        modifier,
        planes: (0..planes)
            .map(|plane| DmaBufPlaneDesc {
                fd_index: plane,
                offset: plane * stride * height,
                stride,
            })
            .collect(),
        fds: (0..planes)
            .map(|_| memory.try_clone_fd().unwrap())
            .collect(),
        _gbm_bo: None,
        framebuffer: None,
    }
}

fn einval() -> anyhow::Error {
    io::Error::from_raw_os_error(libc::EINVAL).into()
}

fn first_choice(attempt: &GbmAllocationAttempt) -> u64 {
    u64::from(attempt.modifiers[0])
}

fn layouts_of(swapchain: &SwapchainBacking) -> Vec<(u32, u64)> {
    let SwapchainBacking::DmaBuf { slots, .. } = swapchain else {
        panic!("not a DMA-BUF swapchain");
    };
    slots
        .iter()
        .map(|slot| (slot.fourcc, slot.modifier))
        .collect()
}

#[test]
fn each_card_agrees_on_its_own_tiling_and_on_linear_only_for_another_cards_display() {
    for gpu in &PROFILES {
        let shared: Vec<_> = gpu.shared.iter().copied().map(Modifier::from).collect();
        assert_eq!(
            negotiated(gpu, gpu, &[Argb, Xrgb], false),
            [Argb, Xrgb].map(|fourcc| ScanoutFormatCandidate {
                fourcc,
                optimal_modifiers: shared.clone(),
                linear: true,
                implicit: false,
            }),
            "{}",
            gpu.name
        );
        for scanout in &PROFILES {
            let attempts = gbm_allocation_attempts(
                &negotiated(scanout, gpu, &[Argb, Xrgb], true),
                SCANOUT_SWAPCHAIN_FLAGS,
            );
            assert!(!attempts.is_empty());
            assert!(
                attempts
                    .iter()
                    .all(|attempt| attempt.linear && attempt.modifiers == [Modifier::Linear]),
                "{} draws for a display of {}",
                gpu.name,
                scanout.name
            );
        }
    }
}

/// A rotated or mirrored display samples the slots and never scans them out,
/// so no driver is asked for a layout its display engine must read.
#[test]
fn a_swapchain_nothing_scans_out_is_never_asked_for_as_one() {
    for gpu in &PROFILES {
        let candidates = negotiated(gpu, gpu, &[Argb, Xrgb], false);
        let scanned = gbm_allocation_attempts(&candidates, SCANOUT_SWAPCHAIN_FLAGS);
        let sampled = gbm_allocation_attempts(&candidates, OFFSCREEN_SWAPCHAIN_FLAGS);
        assert_eq!(sampled.len(), scanned.len());
        for (sampled, scanned) in sampled.iter().zip(&scanned) {
            assert!(!sampled.flags.contains(GbmBufferFlags::SCANOUT));
            assert_eq!(sampled.flags | GbmBufferFlags::SCANOUT, scanned.flags);
            assert_eq!(sampled.modifiers, scanned.modifiers, "{}", gpu.name);
        }
    }
}

/// NVIDIA's GBM answers every linear scanout buffer with `EINVAL`, so a card
/// taken for a foreign one gets no swapchain at all.
#[test]
fn nvidia_gets_its_tiling_at_once_and_nothing_when_taken_for_a_foreign_card() {
    let nvidia = profile("NVIDIA");
    let allocate = |foreign: bool| {
        let mut asked = Vec::new();
        let swapchain = SwapchainBacking::allocate_by_attempts(
            &negotiated(nvidia, nvidia, &[Argb, Xrgb], foreign),
            SCANOUT_SWAPCHAIN_FLAGS,
            |attempt| {
                asked.push(attempt.linear);
                if attempt.linear {
                    return Err(einval());
                }
                Ok(buffer(attempt.fourcc, first_choice(attempt), 1))
            },
        );
        (swapchain, asked)
    };

    let (swapchain, asked) = allocate(false);
    let swapchain = swapchain.unwrap();
    assert_eq!(asked, [false; SWAPCHAIN_SLOT_COUNT]);
    assert_eq!(
        layouts_of(&swapchain),
        [(Argb as u32, NV_TALL); SWAPCHAIN_SLOT_COUNT]
    );
    assert!(!swapchain.is_linear_fallback());

    let (refused, asked) = allocate(true);
    assert_eq!(asked, [true; 4], "each attempt ends at its first buffer");
    let error = format!("{:#}", refused.unwrap_err());
    for attempt in [
        "(AR24) SCANOUT|RENDERING modifiers",
        "(AR24) SCANOUT|RENDERING|LINEAR modifiers",
        "(XR24) SCANOUT|RENDERING modifiers",
        "(XR24) SCANOUT|RENDERING|LINEAR modifiers",
    ] {
        assert!(error.contains(attempt), "{attempt} is missing from {error}");
    }
}

#[test]
fn a_refused_or_unrequested_buffer_moves_the_whole_swapchain_to_the_next_layout() {
    type Answer = fn(&GbmAllocationAttempt, usize) -> Result<DmaBufSlotBacking>;
    let tiled: [(&str, Answer); 4] = [
        ("the driver refuses the layout", |_, _| Err(einval())),
        ("memory runs out at the last buffer", |attempt, slot| {
            if slot + 1 == SWAPCHAIN_SLOT_COUNT {
                return Err(io::Error::from_raw_os_error(libc::ENOMEM).into());
            }
            Ok(buffer(attempt.fourcc, first_choice(attempt), 2))
        }),
        ("the export lost its modifier", |attempt, _| {
            Ok(buffer(attempt.fourcc, IMPLICIT, 1))
        }),
        ("the export names another card's layout", |attempt, _| {
            Ok(buffer(attempt.fourcc, NV_COMPRESSED, 1))
        }),
    ];
    for name in ["AMD", "Intel"] {
        let gpu = profile(name);
        for (reason, answer) in tiled {
            let mut slot = 0;
            let swapchain = SwapchainBacking::allocate_by_attempts(
                &negotiated(gpu, gpu, &[Argb], false),
                SCANOUT_SWAPCHAIN_FLAGS,
                |attempt| {
                    if attempt.linear {
                        return Ok(buffer(attempt.fourcc, LINEAR, 1));
                    }
                    let answered = answer(attempt, slot);
                    slot += 1;
                    answered
                },
            )
            .unwrap_or_else(|error| panic!("{name}, {reason}: {error:#}"));
            assert_eq!(
                layouts_of(&swapchain),
                [(Argb as u32, LINEAR); SWAPCHAIN_SLOT_COUNT],
                "{name}, {reason}"
            );
            assert!(swapchain.is_linear_fallback(), "{name}, {reason}");
        }
    }
}

#[test]
fn every_layout_with_alpha_is_tried_before_the_opaque_format() {
    let gpu = profile("AMD");
    let mut asked = Vec::new();
    let swapchain = SwapchainBacking::allocate_by_attempts(
        &negotiated(gpu, gpu, &[Argb, Xrgb], false),
        SCANOUT_SWAPCHAIN_FLAGS,
        |attempt| {
            asked.push((attempt.fourcc, attempt.linear, attempt.flags));
            match attempt.fourcc {
                Argb => Err(einval()),
                fourcc => Ok(buffer(fourcc, first_choice(attempt), 2)),
            }
        },
    )
    .unwrap();
    let drawn = GbmBufferFlags::SCANOUT | GbmBufferFlags::RENDERING;
    let opaque = (Xrgb, false, drawn);
    assert_eq!(
        asked,
        [
            (Argb, false, drawn),
            (Argb, true, drawn),
            (Argb, true, drawn | GbmBufferFlags::LINEAR),
            opaque,
            opaque,
            opaque,
        ]
    );
    assert_eq!(
        layouts_of(&swapchain),
        [(Xrgb as u32, AMD_DCC); SWAPCHAIN_SLOT_COUNT]
    );
    assert!(!swapchain.is_linear_fallback());
}

/// DCC keeps its metadata in the picture's own memory, so every plane after
/// the first is told apart by its offset alone.
#[test]
fn compression_planes_keep_their_own_offsets_across_a_swapchains_descriptors() {
    let wire = |slots| {
        let swapchain = SwapchainBacking::from_dmabuf_slots(slots, false).unwrap();
        let (slots, fds) = swapchain.to_wire().unwrap();
        let planes: Vec<Vec<_>> = slots
            .into_iter()
            .map(|slot| match slot {
                SwapchainSlotDesc::DmaBuf {
                    planes, modifier, ..
                } => {
                    assert_eq!(modifier, AMD_DCC_RETILE);
                    planes.iter().map(|p| (p.fd_index, p.offset)).collect()
                }
                SwapchainSlotDesc::MemfdShm { .. } => panic!("not a DMA-BUF slot"),
            })
            .collect();
        (planes, fds.len())
    };
    let plane = STRIDE * HEIGHT;
    let slots = || (0..3).map(|_| buffer(Argb, AMD_DCC_RETILE, 3));
    assert_eq!(
        wire(slots().collect()),
        (
            vec![
                vec![(0, 0), (1, plane), (2, 2 * plane)],
                vec![(3, 0), (4, plane), (5, 2 * plane)],
                vec![(6, 0), (7, plane), (8, 2 * plane)],
            ],
            9
        )
    );
    // The same planes named through one descriptor per buffer.
    let single = slots()
        .map(|mut slot| {
            slot.fds.truncate(1);
            slot.planes.iter_mut().for_each(|plane| plane.fd_index = 0);
            slot
        })
        .collect();
    assert_eq!(
        wire(single),
        (
            (0..3)
                .map(|slot| vec![(slot, 0), (slot, plane), (slot, 2 * plane)])
                .collect(),
            3
        )
    );
    let mut torn = buffer(Argb, AMD_DCC_RETILE, 3);
    torn.fds.truncate(2);
    assert!(SwapchainBacking::from_dmabuf_slots(vec![torn], false).is_err());
}

/// A swapchain whose slots have no GBM buffer to export, so that the broker's
/// renderer imports none of them.
pub(super) fn unshowable_swapchain(width: u32, height: u32) -> SwapchainBacking {
    let slots = (0..SWAPCHAIN_SLOT_COUNT).map(|_| sized_buffer((width, height), Argb, LINEAR, 1));
    SwapchainBacking::from_dmabuf_slots(slots.collect(), true).unwrap()
}

fn tiled_swapchain(modifier: u64) -> SwapchainBacking {
    let slots = (0..SWAPCHAIN_SLOT_COUNT).map(|_| buffer(Argb, modifier, 1));
    SwapchainBacking::from_dmabuf_slots(slots.collect(), false).unwrap()
}

/// The 165 Hz display's new swapchain is refused: it draws through shared
/// memory instead, its 60 Hz neighbour never notices, and the renderer that
/// takes over draws into the card's own buffers again.
#[test]
fn a_refused_swapchain_costs_one_display_until_a_renderer_accepts_it() {
    const FAST: u32 = 41;
    const SLOW: u32 = 42;
    let _clock = ScopedRespawnClock::install();
    let importing = peer("importing").with(|b| b.import_dmabuf_swapchains = true);
    let mut host = start_peers(vec![peer("refusing").tel(), importing.tel()], BIN_A);
    cfg_out(&mut host, FAST, WIDTH, HEIGHT, 144_000, 100);
    cfg_out(&mut host, SLOW, WIDTH, HEIGHT, 60_000, 100);
    let before = (
        host.swapchain_generation(FAST),
        host.swapchain_generation(SLOW),
    );
    let configure = |host: &mut RenderDaemonHost, swapchain| {
        host.configure_output_swapchain(FAST, shape(WIDTH, HEIGHT, 165_000, 100), swapchain)
    };

    let error = configure(&mut host, tiled_swapchain(NV_TALL)).unwrap_err();
    assert!(format!("{error:#}").contains("rejected swapchain"));
    assert_eq!(host.total_failures(), 0, "a refusal is not a crash");
    assert_build(&host, "refusing");
    assert_eq!(
        (
            host.swapchain_generation(FAST),
            host.swapchain_generation(SLOW)
        ),
        before,
        "the refused swapchain replaced a working one"
    );
    assert!(host.output_matches(FAST, &shape(WIDTH, HEIGHT, 144_000, 100)));
    submit_ok(&mut host, SLOW);

    let shared = SwapchainBacking::allocate_memfd_shm(WIDTH, HEIGHT, None).unwrap();
    configure(&mut host, shared).unwrap();
    assert!(host.output_matches(FAST, &shape(WIDTH, HEIGHT, 165_000, 100)));
    submit_ok(&mut host, FAST);
    assert!(!host.output_uses_dmabuf_framebuffers(FAST));

    host.fail_active_daemon_and_respawn();
    host.wait_for_warmup();
    assert_build(&host, "importing");
    configure(&mut host, tiled_swapchain(NV_TALL)).unwrap();
    assert_eq!(
        layouts_of(host.output_swapchain(FAST).unwrap()),
        [(Argb as u32, NV_TALL); SWAPCHAIN_SLOT_COUNT]
    );
    submit_ok(&mut host, FAST);
    submit_ok(&mut host, SLOW);
    assert_eq!(host.swapchain_generation(SLOW), before.1);
    host.shutdown();
}

/// A swapchain the scanout card cannot show leaves the display to the broker;
/// the renderer and its other displays go on.
#[test]
fn a_swapchain_that_cannot_be_exported_to_the_scanout_card_is_never_flipped_to() {
    use smithay::utils::DeviceFd;
    let importing = peer("importing").with(|b| b.import_dmabuf_swapchains = true);
    let (mut host, _) = start_single(importing, BIN_A);
    host.configure_output_swapchain(
        7,
        shape(WIDTH, HEIGHT, 144_000, 100),
        tiled_swapchain(LINEAR),
    )
    .unwrap();
    cfg_def(&mut host, 8);
    let card = OwnedFd::from(tempfile::tempfile().unwrap());
    let card = DrmDeviceFd::new(DeviceFd::from(card));
    assert!(host.attach_output_framebuffers(7, &card, true).is_err());
    assert!(!host.output_uses_dmabuf_framebuffers(7));
    assert!(host.swapchain_slot_framebuffer(7, 0).is_err());
    assert!(host.is_running());
    assert_eq!(host.total_failures(), 0);
    submit_ok(&mut host, 8);
    host.shutdown();
}

/// Two programs share a renderer that dies drawing: the one whose layout the
/// driver refused is offered afresh to the next renderer, the other's buffer
/// is handed over without its program doing anything.
#[test]
fn client_layouts_are_judged_again_by_the_renderer_that_replaces_a_dead_one() {
    let _clock = ScopedRespawnClock::install();
    let (first, second) = (tel(), tel());
    let refusing = peer("first").with(|b| {
        b.refuse_client_modifiers = vec![INTEL_RENDER_CCS, AMD_DCC];
        b.crash_on_frame = Some(2);
    });
    let mut host = start_peers(
        vec![(refusing, first.clone()), (peer("second"), second.clone())],
        BIN_A,
    );
    cfg_def(&mut host, 1);
    let offer = |host: &mut RenderDaemonHost, id: u64, surface: u64, modifier: u64, planes| {
        let buffer = buffer(Xrgb, modifier, planes);
        let backing = ClientBufferBacking::DmaBuf {
            width: buffer.width,
            height: buffer.height,
            fourcc: buffer.fourcc,
            modifier,
            y_inverted: false,
            planes: buffer.planes,
        };
        host.register_client_buffer(id, modifier, surface, backing, buffer.fds)
            .unwrap()
    };

    assert!(offer(&mut host, 1, 10, AMD_TILED, 1));
    for buffer in 2..5 {
        assert!(!offer(&mut host, buffer, 11, AMD_DCC, 2));
    }
    assert!(!offer(&mut host, 5, 12, INTEL_RENDER_CCS, 2));
    assert_eq!(
        first.log().buffer_offers,
        3,
        "a refused layout was asked about again"
    );
    assert_eq!(host.client_buffer_ids(), [1]);
    submit_ok(&mut host, 1);
    assert_recovering(sub(&mut host, 1));
    assert_eq!(host.client_buffer_ids(), [1], "the program kept its buffer");

    host.wait_for_warmup();
    assert_build(&host, "second");
    assert_eq!(second.log().buffers_registered, 1);
    assert!(!host.client_buffer_refused(AMD_DCC));
    assert!(offer(&mut host, 6, 11, AMD_DCC, 2));
    assert_eq!(host.client_buffer_ids(), [1, 6]);
    submit_ok(&mut host, 1);
    host.shutdown();
}
