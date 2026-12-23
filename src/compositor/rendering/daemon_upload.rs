//! Presenting a render daemon frame no display can scan out
//! (`docs/agents/reference/RENDER_ENGINE.md` §3.5).
//!
//! A daemon on Tier 1 or Tier 0, or on Tier 2 without the DMA-BUF
//! extensions, draws into `MemfdShm` swapchain slots: shared memory, which a
//! display cannot scan out. The broker copies such a frame into one GLES
//! texture per display, which it keeps from frame to frame, and draws that
//! texture as the display's frame, with the pointer in front. After the
//! first frame only the rows the daemon's damage covers are copied, and the
//! texture's own damage says which rows changed, so the display repaints no
//! more than that either. A display that scans out daemon frames needs none
//! of this.

use super::*;
use seeddesk_core::renderer_protocol::{DamageRectF, ScenePlaneKind};
use smithay::backend::renderer::ImportMem;
use std::ops::Range;

/// The pixel layout of a `MemfdShm` slot: encoded sRGB, red first in memory,
/// four bytes a pixel. The frame is opaque, so its fourth byte is ignored.
const SLOT_FOURCC: Fourcc = Fourcc::Xbgr8888;

/// True only when `mode` forces a tier and `!colour_managed` (copies hold encoded sRGB).
/// Because the broker loop waits for `MemfdShm` draw replies, `auto` keeps the broker drawing
/// directly.
#[must_use]
pub(in crate::compositor) fn shows_memfd_frames(
    mode: super::render_mode::RenderMode,
    colour_managed: bool,
) -> bool {
    mode.forced_tier().is_some() && !colour_managed
}

/// The bands of whole rows `damage` covers, top to bottom, merged where they
/// overlap or touch, and clamped to a frame `height` rows tall.
#[must_use]
pub(in crate::compositor) fn damaged_rows(damage: &[DamageRectF], height: u32) -> Vec<Range<u32>> {
    let mut bands: Vec<Range<u32>> = damage
        .iter()
        .filter(|rect| {
            rect.width > 0.0 && rect.height > 0.0 && rect.y.is_finite() && rect.height.is_finite()
        })
        .filter_map(|rect| {
            let top = rect.y.floor().clamp(0.0, height as f32) as u32;
            let bottom = (rect.y + rect.height).ceil().clamp(0.0, height as f32) as u32;
            (top < bottom).then_some(top..bottom)
        })
        .collect();
    bands.sort_by_key(|band| band.start);
    let mut merged: Vec<Range<u32>> = Vec::with_capacity(bands.len());
    for band in bands {
        match merged.last_mut() {
            Some(last) if band.start <= last.end => last.end = last.end.max(band.end),
            _ => merged.push(band),
        }
    }
    merged
}

/// Which run of daemon frames a texture continues: each frame's damage
/// counts from the frame before it in the same run. A new swapchain,
/// another daemon or another plane starts a new run, which is copied whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct FrameRun {
    /// The output's swapchain generation ([`super::daemon_host::RenderDaemonHost::swapchain_generation`]).
    pub(in crate::compositor) swapchain: Option<u64>,
    /// Which daemon drew it ([`super::daemon_host::RenderDaemonHost::daemon_serial`]).
    pub(in crate::compositor) daemon: u64,
    /// Daemon tracks damage per plane; switching planes (e.g. lock screen to Normal) must force a
    /// full upload.
    pub(in crate::compositor) plane: ScenePlaneKind,
}

pub(in crate::compositor) struct SlotFrame<'a> {
    pub(in crate::compositor) pixels: &'a [u8],
    pub(in crate::compositor) width: u32,
    pub(in crate::compositor) height: u32,
    pub(in crate::compositor) stride: u32,
    /// What changed since the run's previous frame, in output pixels.
    pub(in crate::compositor) damage: &'a [DamageRectF],
    pub(in crate::compositor) unchanged: bool,
    pub(in crate::compositor) run: FrameRun,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::compositor) struct Uploaded {
    pub(in crate::compositor) rows: u32,
    /// The whole frame was copied: the texture began a run.
    pub(in crate::compositor) whole: bool,
}

#[derive(Debug)]
pub(in crate::compositor) struct DaemonFrameTexture {
    id: Id,
    texture: GlesTexture,
    size: (u32, u32),
    /// The run whose frames the texture holds; `None` once a copy failed,
    /// so the next frame is copied whole.
    run: Option<FrameRun>,
    damage: DamageBag<i32, Physical>,
}

impl DaemonFrameTexture {
    #[must_use]
    pub(in crate::compositor) fn texture(&self) -> &GlesTexture {
        &self.texture
    }

    #[must_use]
    pub(in crate::compositor) fn element(&self) -> DaemonFrameElement {
        DaemonFrameElement {
            id: self.id.clone(),
            texture: self.texture.clone(),
            decoded: None,
            geometry: SmithayRectangle::from_size((self.size.0 as i32, self.size.1 as i32).into()),
            damage: self.damage.snapshot(),
        }
    }
}

/// Copies `frame` into `held`, the display's texture: whole when the
/// texture is new, another size, or holds another run; otherwise only the
/// damaged rows, and nothing for an unchanged frame.
pub(in crate::compositor) fn upload_daemon_frame(
    held: &mut Option<DaemonFrameTexture>,
    renderer: &mut GlesRenderer,
    frame: &SlotFrame<'_>,
) -> Result<Uploaded> {
    let SlotFrame {
        pixels,
        width,
        height,
        stride,
        damage,
        unchanged,
        run,
    } = *frame;
    ensure!(
        width > 0 && height > 0,
        "a daemon frame of {width} x {height} pixels has nothing to show"
    );
    let row_bytes = width as usize * 4;
    // The renderer reads a region out of a whole frame whose rows lie back
    // to back, as the broker allocates every slot.
    ensure!(
        stride as usize == row_bytes,
        "a daemon frame whose rows are {stride} bytes apart, not {row_bytes}, cannot be copied"
    );
    ensure!(
        pixels.len() >= row_bytes * height as usize,
        "the daemon frame holds {} bytes, short of {width} x {height} pixels",
        pixels.len()
    );
    let size = (width, height);
    let whole =
        SmithayRectangle::<i32, BufferCoord>::from_size((width as i32, height as i32).into());
    let continues = held
        .as_ref()
        .is_some_and(|texture| texture.size == size && texture.run == Some(run));
    if !continues {
        match held.as_mut().filter(|texture| texture.size == size) {
            Some(texture) => {
                texture.run = None;
                renderer
                    .update_memory(&texture.texture, pixels, whole)
                    .context("copy a whole daemon frame into its display's texture")?;
                texture.damage.add([SmithayRectangle::from_size(
                    (width as i32, height as i32).into(),
                )]);
                texture.run = Some(run);
            }
            None => {
                let texture = renderer
                    .import_memory(
                        pixels,
                        SLOT_FOURCC,
                        (width as i32, height as i32).into(),
                        false,
                    )
                    .context("make a texture for a display's daemon frames")?;
                *held = Some(DaemonFrameTexture {
                    id: Id::new(),
                    texture,
                    size,
                    run: Some(run),
                    damage: DamageBag::default(),
                });
            }
        }
        return Ok(Uploaded {
            rows: height,
            whole: true,
        });
    }
    let texture = held.as_mut().expect("a continuing run has its texture");
    if unchanged {
        return Ok(Uploaded::default());
    }
    let bands = damaged_rows(damage, height);
    for band in &bands {
        let region = SmithayRectangle::<i32, BufferCoord>::new(
            (0, band.start as i32).into(),
            (width as i32, (band.end - band.start) as i32).into(),
        );
        if let Err(error) = renderer.update_memory(&texture.texture, pixels, region) {
            texture.run = None;
            return Err(error)
                .context("copy a daemon frame's damaged rows into its display's texture");
        }
    }
    texture.damage.add(bands.iter().map(|band| {
        SmithayRectangle::<i32, Physical>::new(
            (0, band.start as i32).into(),
            (width as i32, (band.end - band.start) as i32).into(),
        )
    }));
    Ok(Uploaded {
        rows: bands.iter().map(|band| band.end - band.start).sum(),
        whole: false,
    })
}

/// A display's daemon frame, drawn opaque across the whole display. Its
/// geometry is in the display's pixels, whatever scale the display's
/// clients are told.
#[derive(Clone, Debug)]
pub(in crate::compositor) struct DaemonFrameElement {
    id: Id,
    texture: GlesTexture,
    /// The same picture as light, where the display blends linearly.
    decoded: Option<managed::SceneTexture>,
    geometry: SmithayRectangle<i32, Physical>,
    damage: DamageSnapshot<i32, Physical>,
}

impl DaemonFrameElement {
    #[must_use]
    pub(super) fn showing(
        id: Id,
        texture: GlesTexture,
        decoded: Option<managed::SceneTexture>,
        geometry: SmithayRectangle<i32, Physical>,
        damage: DamageSnapshot<i32, Physical>,
    ) -> Self {
        Self {
            id,
            texture,
            decoded,
            geometry,
            damage,
        }
    }
}

impl Element for DaemonFrameElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.damage.current_commit()
    }

    fn src(&self) -> SmithayRectangle<f64, BufferCoord> {
        SmithayRectangle::from_size(
            SmithaySize::<i32, BufferCoord>::from((self.geometry.size.w, self.geometry.size.h))
                .to_f64(),
        )
    }

    fn geometry(&self, _scale: SmithayScale<f64>) -> SmithayRectangle<i32, Physical> {
        self.geometry
    }

    fn damage_since(
        &self,
        _scale: SmithayScale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.damage.damage_since(commit).unwrap_or_else(|| {
            DamageSet::from_slice(&[SmithayRectangle::from_size(self.geometry.size)])
        })
    }

    fn opaque_regions(&self, _scale: SmithayScale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::from_slice(&[self.geometry])
    }
}

impl RenderElement<GlesRenderer> for DaemonFrameElement {
    fn draw(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        opaque_regions: &[SmithayRectangle<i32, Physical>],
    ) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
        if let Some(decoded) = &self.decoded {
            return decoded.draw(
                frame,
                src,
                dst,
                damage,
                opaque_regions,
                Transform::Normal,
                1.0,
                None,
            );
        }
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            1.0,
            None,
            &[],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::headless::software_rendering::SoftwareRendering;
    use smithay::backend::renderer::damage::OutputDamageTracker;
    use smithay::backend::renderer::{Bind, ExportMem, Offscreen};

    fn rect(y: f32, height: f32) -> DamageRectF {
        DamageRectF {
            x: 3.0,
            y,
            width: 5.0,
            height,
        }
    }

    #[test]
    fn only_a_forced_tier_shows_memfd_frames_and_never_while_colour_managed() {
        use super::super::render_mode::RenderMode;
        use seeddesk_core::renderer_protocol::RendererBackendKind;
        assert!(!shows_memfd_frames(RenderMode::Auto, false));
        assert!(!shows_memfd_frames(RenderMode::Broker, false));
        for tier in RendererBackendKind::ALL {
            assert!(
                shows_memfd_frames(RenderMode::Tier(tier), false),
                "{tier:?}"
            );
            assert!(
                !shows_memfd_frames(RenderMode::Tier(tier), true),
                "{tier:?}"
            );
        }
    }

    #[test]
    fn damage_becomes_merged_bands_of_whole_rows_inside_the_frame() {
        assert!(damaged_rows(&[], 8).is_empty());
        // Partly covered rows count whole; touching and overlapping bands merge.
        assert_eq!(
            damaged_rows(&[rect(5.5, 1.0), rect(1.2, 0.5), rect(2.0, 1.0)], 8),
            vec![1..3, 5..7]
        );
        assert_eq!(
            damaged_rows(&[rect(0.0, 2.0), rect(1.0, 4.0)], 8),
            vec![0..5]
        );
        // Clamped to the frame; empty, inverted and non-finite rects add nothing.
        assert_eq!(
            damaged_rows(&[rect(-4.0, 6.0), rect(7.5, 9.0)], 8),
            vec![0..2, 7..8]
        );
        assert!(damaged_rows(
            &[
                rect(3.0, 0.0),
                rect(3.0, -1.0),
                rect(f32::NAN, 2.0),
                rect(20.0, 2.0)
            ],
            8
        )
        .is_empty());
    }

    fn frame(width: u32, height: u32, paint: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| paint(x, y))
            .collect()
    }

    /// The display's picture of `element`, read back as RGBA rows top first,
    /// drawn the way a display's frame is: on a fractional scale, which the
    /// element must not stretch by.
    fn shown(
        renderer: &mut GlesRenderer,
        element: &DaemonFrameElement,
        size: (u32, u32),
    ) -> Vec<u8> {
        let (width, height) = (size.0 as i32, size.1 as i32);
        let mut target: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (width, height).into())
            .unwrap();
        let mut framebuffer = renderer.bind(&mut target).unwrap();
        OutputDamageTracker::new((width, height), 1.5, Transform::Normal)
            .render_output(
                renderer,
                &mut framebuffer,
                0,
                std::slice::from_ref(element),
                [1.0, 0.0, 1.0, 1.0],
            )
            .unwrap();
        let mapping = renderer
            .copy_framebuffer(
                &framebuffer,
                SmithayRectangle::from_size((width, height).into()),
                Fourcc::Abgr8888,
            )
            .unwrap();
        renderer.map_texture(&mapping).unwrap().to_vec()
    }

    fn opaque(pixels: &[u8]) -> Vec<u8> {
        let (pixels, _) = pixels.as_chunks::<4>();
        pixels
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect()
    }

    #[test]
    fn a_daemon_frame_becomes_the_shown_pixels_and_later_frames_copy_only_damaged_rows() {
        seeddesk_test_seal::seal_test!();
        let mut software = SoftwareRendering::new().unwrap();
        let renderer = &mut software.renderer;
        let (width, height) = (16, 8);
        let run = FrameRun {
            swapchain: Some(1),
            daemon: 1,
            plane: ScenePlaneKind::Normal,
        };
        let first = frame(width, height, |x, y| [x as u8 * 9, y as u8 * 20, 40, 17]);
        let mut held = None;
        fn slot<'a>(
            pixels: &'a [u8],
            damage: &'a [DamageRectF],
            unchanged: bool,
            run: FrameRun,
        ) -> SlotFrame<'a> {
            SlotFrame {
                pixels,
                width: 16,
                height: 8,
                stride: 16 * 4,
                damage,
                unchanged,
                run,
            }
        }

        assert_eq!(
            upload_daemon_frame(&mut held, renderer, &slot(&first, &[], false, run)).unwrap(),
            Uploaded {
                rows: height,
                whole: true
            }
        );
        let element = held.as_ref().unwrap().element();
        assert_eq!(shown(renderer, &element, (width, height)), opaque(&first));

        // The next frame changed rows 3 and 4, and, undeclared, row 0: only
        // the damaged rows are copied, and only they are damaged.
        let second = frame(width, height, |x, y| match y {
            0 | 3 | 4 => [200, x as u8, 7, 255],
            _ => [x as u8 * 9, y as u8 * 20, 40, 17],
        });
        let commit = element.current_commit();
        assert_eq!(
            upload_daemon_frame(
                &mut held,
                renderer,
                &slot(&second, &[rect(3.2, 1.5)], false, run)
            )
            .unwrap(),
            Uploaded {
                rows: 2,
                whole: false
            }
        );
        let element = held.as_ref().unwrap().element();
        assert_eq!(
            element
                .damage_since(SmithayScale::from(1.5), Some(commit))
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![SmithayRectangle::new((0, 3).into(), (16, 2).into())]
        );
        let mut expected = opaque(&second);
        expected[..width as usize * 4].copy_from_slice(&opaque(&first)[..width as usize * 4]);
        assert_eq!(shown(renderer, &element, (width, height)), expected);

        let commit = element.current_commit();
        assert_eq!(
            upload_daemon_frame(
                &mut held,
                renderer,
                &slot(&second, &[rect(0.0, 8.0)], true, run)
            )
            .unwrap(),
            Uploaded::default()
        );
        assert_eq!(held.as_ref().unwrap().element().current_commit(), commit);

        // Another daemon starts another run, copied whole into the same texture.
        let id = element.id().clone();
        let respawned = FrameRun { daemon: 2, ..run };
        assert_eq!(
            upload_daemon_frame(&mut held, renderer, &slot(&second, &[], false, respawned))
                .unwrap(),
            Uploaded {
                rows: height,
                whole: true
            }
        );
        let element = held.as_ref().unwrap().element();
        assert_eq!(element.id(), &id);
        assert_eq!(shown(renderer, &element, (width, height)), opaque(&second));

        let small = frame(4, 2, |_, _| [1, 2, 3, 4]);
        upload_daemon_frame(
            &mut held,
            renderer,
            &SlotFrame {
                pixels: &small,
                width: 4,
                height: 2,
                stride: 16,
                damage: &[],
                unchanged: false,
                run: respawned,
            },
        )
        .unwrap();
        let element = held.as_ref().unwrap().element();
        assert_ne!(element.id(), &id);
        assert_eq!(shown(renderer, &element, (4, 2)), opaque(&small));

        let mut refused = None;
        for (pixels, stride) in [(&first[..], width * 4 + 4), (&first[..40], width * 4)] {
            assert!(upload_daemon_frame(
                &mut refused,
                renderer,
                &SlotFrame {
                    pixels,
                    stride,
                    ..slot(&first, &[], false, run)
                },
            )
            .is_err());
        }
        assert!(refused.is_none());
    }

    #[test]
    fn a_frame_on_another_plane_is_copied_whole_and_so_is_the_return_from_it() {
        seeddesk_test_seal::seal_test!();
        let mut software = SoftwareRendering::new().unwrap();
        let renderer = &mut software.renderer;
        let (width, height) = (8_u32, 4_u32);
        let desktop = frame(width, height, |x, y| [x as u8 * 30, y as u8 * 60, 9, 255]);
        let lock = frame(width, height, |_, _| [5, 5, 5, 255]);
        let normal = FrameRun {
            swapchain: Some(3),
            daemon: 7,
            plane: ScenePlaneKind::Normal,
        };
        let exclusive = FrameRun {
            plane: ScenePlaneKind::Exclusive,
            ..normal
        };
        fn slot(pixels: &[u8], unchanged: bool, run: FrameRun) -> SlotFrame<'_> {
            SlotFrame {
                pixels,
                width: 8,
                height: 4,
                stride: 8 * 4,
                damage: &[],
                unchanged,
                run,
            }
        }
        let mut held = None;
        upload_daemon_frame(&mut held, renderer, &slot(&desktop, false, normal)).unwrap();
        assert_eq!(
            upload_daemon_frame(&mut held, renderer, &slot(&lock, false, exclusive)).unwrap(),
            Uploaded {
                rows: height,
                whole: true
            }
        );
        let element = held.as_ref().unwrap().element();
        assert_eq!(shown(renderer, &element, (width, height)), opaque(&lock));
        // Unlocked, the daemon's first desktop frame is a reused one, with no
        // damage: the desktop is still copied whole, so the lock screen
        // never stays on the display.
        assert_eq!(
            upload_daemon_frame(&mut held, renderer, &slot(&desktop, true, normal)).unwrap(),
            Uploaded {
                rows: height,
                whole: true
            }
        );
        let element = held.as_ref().unwrap().element();
        assert_eq!(shown(renderer, &element, (width, height)), opaque(&desktop));
    }

    /// Measures 4K frame copy cost on the software renderer (prints timing, asserts no threshold):
    /// `make focused CMD='./scripts/cargo.sh test -p seeddesk --all-features --lib -- --ignored
    /// --nocapture measure_daemon_frame_upload_at_4k'`
    #[test]
    #[ignore = "opt-in workload measuring the 4K MemfdShm frame copy; no timing threshold"]
    fn measure_daemon_frame_upload_at_4k() {
        seeddesk_test_seal::seal_test!();
        let clock_directory = tempfile::tempdir().unwrap();
        crate::clock::harness::HarnessClock::install(clock_directory.path()).measure_real_time();
        let mut software = SoftwareRendering::new().unwrap();
        let renderer = &mut software.renderer;
        let (width, height) = (3840_u32, 2160_u32);
        let pixels = frame(width, height, |x, y| [x as u8, y as u8, (x ^ y) as u8, 255]);
        let run = FrameRun {
            swapchain: Some(1),
            daemon: 1,
            plane: ScenePlaneKind::Normal,
        };
        let mut held = None;
        let mut time =
            |label: &str, damage: &[DamageRectF], held: &mut Option<DaemonFrameTexture>| {
                let started = crate::clock::measurement();
                let uploaded = upload_daemon_frame(
                    held,
                    renderer,
                    &SlotFrame {
                        pixels: &pixels,
                        width,
                        height,
                        stride: width * 4,
                        damage,
                        unchanged: false,
                        run,
                    },
                )
                .unwrap();
                // The copy is done once the renderer has the pixels.
                renderer.with_context(|gl| unsafe { gl.Finish() }).unwrap();
                let took = crate::clock::measured_since(started);
                println!(
                    "daemon_frame_upload_4k case={label} rows={} took_us={}",
                    uploaded.rows,
                    took.as_micros()
                );
            };
        time("first_frame_whole", &[], &mut held);
        time(
            "full_damage",
            &[DamageRectF {
                x: 0.0,
                y: 0.0,
                width: 3840.0,
                height: 2160.0,
            }],
            &mut held,
        );
        time(
            "window_400_rows",
            &[DamageRectF {
                x: 900.0,
                y: 600.0,
                width: 1200.0,
                height: 400.0,
            }],
            &mut held,
        );
        time(
            "clock_24_rows",
            &[DamageRectF {
                x: 3700.0,
                y: 2130.0,
                width: 120.0,
                height: 24.0,
            }],
            &mut held,
        );
    }
}
