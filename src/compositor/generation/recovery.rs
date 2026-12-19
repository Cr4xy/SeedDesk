//! A generation-declared escape route, prepared without blocking the broker.
//! The broker owns worker replacement, retry bounds, and its fallback notice;
//! the replacement worker owns appearance recovery policy.
use super::*;
use crate::desktop_protocol::{
    device_pixel_scene_units, raster_image_identity, RasterImage, RasterSceneElement, SceneRect,
    SCENE_UNITS_PER_PIXEL,
};
use seeddesk_ui::appearance::theme::shell::{ShellPalette, ShellStatus};
use seeddesk_ui::text_layout::{
    fonts::sans_bytes, raster::rasterize, shape_line, Direction, FaceId, FontFace,
};

/// Maximum automatic desktop recoveries committed within one failure burst
/// before the broker stops retrying and shows the manual-reload notice.
pub(in crate::compositor) const MAX_AUTOMATIC_DESKTOP_RECOVERIES: u32 = 2;

/// Continuous time a recovered generation must run without failing before the
/// automatic recovery burst counter resets.
pub(in crate::compositor) const DESKTOP_RECOVERY_STABLE_WINDOW: Duration = Duration::from_secs(30);

pub(in crate::compositor) const BROKER_RECOVERY_NOTICE_TITLE: &str = "Desktop controls stopped";
pub(in crate::compositor) const BROKER_RECOVERY_NOTICE_BODY: &str =
    "Your applications are still open. Press Super+W to reload the desktop.";
pub(in crate::compositor) const BROKER_FAILURE_PLATE_TEXT: &str =
    "Microphone, camera and screen sharing can't be checked";

#[derive(Debug, Default)]
pub(in crate::compositor) struct DesktopRecoveryState {
    attempts_in_burst: u32,
    last_recovered_at: Option<Instant>,
    notice_active: bool,
    failure_plate: bool,
    notice_revision: u64,
    notice_cache: Vec<(scene::OutputGrid, bool, bool, Vec<RasterSceneElement>)>,
}

impl DesktopRecoveryState {
    #[cfg(test)]
    pub(in crate::compositor) fn notice_active(&self) -> bool {
        self.notice_active
    }

    #[cfg(test)]
    pub(in crate::compositor) fn attempts_in_burst(&self) -> u32 {
        self.attempts_in_burst
    }

    /// Allow rendering when already locked on the Exclusive plane so the fixed failure plate can
    /// still draw.
    pub(in crate::compositor) fn rendering_blocked_by_lock(&self, wayland: &WaylandState) -> bool {
        wayland.desktop_power.lock_required
            && !(wayland.desktop_appearance.lock_screen
                && wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
                && self.failure_plate
                && wayland.desktop_error.is_some())
    }

    pub(in crate::compositor) fn notice_for_grid(
        &mut self,
        grid: scene::OutputGrid,
        desktop_failed: bool,
        session_locked: bool,
    ) -> Option<(&[RasterSceneElement], u64)> {
        let show_notice = self.notice_active && desktop_failed && !session_locked;
        let show_plate = self.failure_plate && desktop_failed;
        if (!show_notice && !show_plate) || grid.device_width <= 0 || grid.device_height <= 0 {
            return None;
        }
        let key_bits = u64::from(show_notice) | (u64::from(show_plate) << 1);
        let revision = self.notice_revision.wrapping_mul(4) | key_bits;
        if let Some(index) =
            self.notice_cache
                .iter()
                .position(|(cached_grid, cached_notice, cached_plate, _)| {
                    *cached_grid == grid
                        && *cached_notice == show_notice
                        && *cached_plate == show_plate
                })
        {
            return Some((self.notice_cache[index].3.as_slice(), revision));
        }
        let scale = f32::from(u16::try_from(grid.scale_percent.max(1)).unwrap_or(100)) / 100.0;
        let px = |logical: f32| -> i32 { (logical * scale).round().max(1.0) as i32 };
        let mut elements = Vec::with_capacity(usize::from(show_notice) + usize::from(show_plate));
        let plate_top = if show_notice {
            let (notice, notice_bottom) = build_broker_recovery_notice(grid);
            elements.push(notice);
            notice_bottom + px(8.0)
        } else {
            px(16.0)
        };
        if show_plate {
            elements.push(build_failure_plate(grid, plate_top));
        }
        self.notice_cache
            .push((grid, show_notice, show_plate, elements));
        self.notice_cache
            .last()
            .map(|(_, _, _, elements)| (elements.as_slice(), revision))
    }
}

fn notice_font() -> Option<&'static FontFace<'static>> {
    static FONT: std::sync::OnceLock<Option<FontFace<'static>>> = std::sync::OnceLock::new();
    FONT.get_or_init(|| FontFace::from_bytes(FaceId(0x5265_636f_7665_7279), sans_bytes(), 0))
        .as_ref()
}

fn wrap_notice_lines(
    text: &str,
    font: &FontFace<'_>,
    size: f32,
    max_width: f32,
) -> Vec<seeddesk_ui::text_layout::LineLayout> {
    let whole = shape_line(
        text,
        std::slice::from_ref(font),
        size,
        Direction::LeftToRight,
        None,
    );
    if whole.width <= max_width || !text.contains(' ') {
        return vec![whole];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_owned()
        } else {
            format!("{current} {word}")
        };
        let shaped = shape_line(
            &candidate,
            std::slice::from_ref(font),
            size,
            Direction::LeftToRight,
            None,
        );
        if !current.is_empty() && shaped.width > max_width {
            lines.push(shape_line(
                &current,
                std::slice::from_ref(font),
                size,
                Direction::LeftToRight,
                None,
            ));
            current = word.to_owned();
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        lines.push(shape_line(
            &current,
            std::slice::from_ref(font),
            size,
            Direction::LeftToRight,
            None,
        ));
    }
    lines
}

struct GlyphClip {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[allow(clippy::too_many_arguments)]
fn paint_line_glyphs(
    pixels: &mut [u8],
    width: usize,
    font: &FontFace<'_>,
    line: &seeddesk_ui::text_layout::LineLayout,
    size: f32,
    text_x: i32,
    baseline_y: i32,
    clip: GlyphClip,
    rgb: [u8; 3],
) {
    for glyph in &line.glyphs {
        let Some(mask) = rasterize(font, glyph.glyph, size) else {
            continue;
        };
        let gx = text_x + glyph.x.round() as i32 + mask.left;
        let gy = baseline_y + glyph.y.round() as i32 + mask.top;
        for my in 0..mask.height {
            let py = gy + my;
            if py < clip.top || py >= clip.bottom {
                continue;
            }
            let mask_row = (my as usize) * (mask.width as usize);
            let pixel_row = (py as usize) * width * 4;
            for mx in 0..mask.width {
                let px = gx + mx;
                if px < clip.left || px >= clip.right {
                    continue;
                }
                let alpha = u16::from(mask.mask[mask_row + mx as usize]);
                if alpha == 0 {
                    continue;
                }
                let inv = 255 - alpha;
                let offset = pixel_row + (px as usize) * 4;
                for channel in 0..3 {
                    let fg = u16::from(rgb[channel]);
                    let bg = u16::from(pixels[offset + channel]);
                    pixels[offset + channel] = ((fg * alpha + bg * inv + 127) / 255) as u8;
                }
                pixels[offset + 3] = 255;
            }
        }
    }
}

fn fill_raster_rect(pixels: &mut [u8], size: (i32, i32), bounds: [i32; 4], rgba: [u8; 4]) {
    let (width, height) = size;
    let [x0, y0, x1, y1] = bounds;
    let x0 = x0.clamp(0, width);
    let y0 = y0.clamp(0, height);
    let x1 = x1.clamp(x0, width);
    let y1 = y1.clamp(y0, height);
    let stride = width as usize * 4;
    for y in y0..y1 {
        let row = (y as usize) * stride;
        for x in x0..x1 {
            let offset = row + (x as usize) * 4;
            pixels[offset..offset + 4].copy_from_slice(&rgba);
        }
    }
}

fn raster_element_on_grid(
    grid: scene::OutputGrid,
    dev_x: i32,
    dev_y: i32,
    dev_w: i32,
    dev_h: i32,
    pixels: Vec<u8>,
) -> RasterSceneElement {
    let width = u32::try_from(dev_w).expect("raster width is positive");
    let height = u32::try_from(dev_h).expect("raster height is positive");
    let id = raster_image_identity(width, height, &pixels);
    let origin_x = grid.rectangle.x.saturating_mul(SCENE_UNITS_PER_PIXEL);
    let origin_y = grid.rectangle.y.saturating_mul(SCENE_UNITS_PER_PIXEL);
    let left = origin_x.saturating_add(device_pixel_scene_units(dev_x, grid.scale_percent));
    let top = origin_y.saturating_add(device_pixel_scene_units(dev_y, grid.scale_percent));
    let right =
        origin_x.saturating_add(device_pixel_scene_units(dev_x + dev_w, grid.scale_percent));
    let bottom =
        origin_y.saturating_add(device_pixel_scene_units(dev_y + dev_h, grid.scale_percent));
    RasterSceneElement {
        solid_elements_before: 0,
        rectangle: SceneRect {
            x: left,
            y: top,
            width: (right - left).max(1),
            height: (bottom - top).max(1),
        },
        image: Arc::new(RasterImage {
            id,
            width,
            height,
            pixels: Arc::from(pixels),
        }),
        pointer_opaque: false,
    }
}

fn line_height(line: &seeddesk_ui::text_layout::LineLayout, fallback: f32) -> i32 {
    let measured = (line.ascent - line.descent).ceil();
    if measured > 0.0 {
        measured as i32
    } else {
        fallback.ceil().max(1.0) as i32
    }
}

fn build_broker_recovery_notice(grid: scene::OutputGrid) -> (RasterSceneElement, i32) {
    let scale = f32::from(u16::try_from(grid.scale_percent.max(1)).unwrap_or(100)) / 100.0;
    let px = |logical: f32| -> i32 { (logical * scale).round().max(1.0) as i32 };
    let border = px(1.0);
    let accent_w = px(5.0);
    let pad_x = px(16.0);
    let pad_y = px(12.0);
    let line_gap = px(6.0);
    let body_gap = px(4.0);
    let margin = px(16.0);

    let max_banner_w = (grid.device_width - 2 * margin)
        .max(1)
        .min(grid.device_width.max(1));
    let max_banner_h = (grid.device_height - 2 * margin)
        .max(1)
        .min(grid.device_height.max(1));
    let chrome_w = border * 2 + accent_w + pad_x * 2;
    let max_text_w = (max_banner_w - chrome_w).max(1) as f32;

    let title_size = (16.0 * scale).clamp(8.0, 96.0);
    let body_size = (13.5 * scale).clamp(8.0, 96.0);
    let font = notice_font();
    let (title_lines, body_lines) = if let Some(font) = font {
        (
            wrap_notice_lines(BROKER_RECOVERY_NOTICE_TITLE, font, title_size, max_text_w),
            wrap_notice_lines(BROKER_RECOVERY_NOTICE_BODY, font, body_size, max_text_w),
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let max_line_w = title_lines
        .iter()
        .chain(&body_lines)
        .map(|line| line.width.ceil() as i32)
        .max()
        .unwrap_or_else(|| px(320.0));
    let title_total_h: i32 = title_lines
        .iter()
        .enumerate()
        .map(|(index, line)| line_height(line, title_size) + if index > 0 { body_gap } else { 0 })
        .sum();
    let body_total_h: i32 = body_lines
        .iter()
        .enumerate()
        .map(|(index, line)| line_height(line, body_size) + if index > 0 { body_gap } else { 0 })
        .sum();
    let content_h = if title_total_h == 0 && body_total_h == 0 {
        px(44.0)
    } else {
        title_total_h
            + if title_total_h > 0 && body_total_h > 0 {
                line_gap
            } else {
                0
            }
            + body_total_h
    };

    let banner_w = (chrome_w + max_line_w).clamp(1, max_banner_w);
    let banner_h = (border * 2 + pad_y * 2 + content_h).clamp(1, max_banner_h);
    let dev_x = ((grid.device_width - banner_w) / 2).max(0);
    let dev_y = margin
        .min(grid.device_height.saturating_sub(banner_h))
        .max(0);

    let width = banner_w as usize;
    let height = banner_h as usize;
    let panel_rgba = ShellPalette::ORIGINAL.notification.premultiplied();
    let title_rgba = ShellPalette::ORIGINAL.text.to_rgba();
    let body_rgba = ShellPalette::ORIGINAL.notification_detail.to_rgba();
    let mut pixels = vec![0_u8; width * height * 4];
    for pixel in pixels.as_chunks_mut::<4>().0 {
        *pixel = panel_rgba;
    }

    let failure_rgba = ShellStatus::ORIGINAL.critical.premultiplied();
    // Crisp failure-colour border and left notice band (AGENTS.md notice band).
    let size = (banner_w, banner_h);
    fill_raster_rect(&mut pixels, size, [0, 0, banner_w, border], failure_rgba);
    fill_raster_rect(
        &mut pixels,
        size,
        [0, banner_h - border, banner_w, banner_h],
        failure_rgba,
    );
    fill_raster_rect(&mut pixels, size, [0, 0, border, banner_h], failure_rgba);
    fill_raster_rect(
        &mut pixels,
        size,
        [banner_w - border, 0, banner_w, banner_h],
        failure_rgba,
    );
    fill_raster_rect(
        &mut pixels,
        size,
        [border, border, border + accent_w, banner_h - border],
        failure_rgba,
    );

    if let Some(font) = font {
        let clip_left = (border + accent_w + pad_x / 2).min(banner_w);
        let clip_top = border.min(banner_h);
        let clip_right = (banner_w - border).max(clip_left);
        let clip_bottom = (banner_h - border).max(clip_top);
        let text_x = border + accent_w + pad_x;
        let mut cursor_y = border + pad_y;
        let mut paint_lines = |lines: &[seeddesk_ui::text_layout::LineLayout],
                               size: f32,
                               rgb: [u8; 3],
                               gap_after: i32| {
            for (index, line) in lines.iter().enumerate() {
                if index > 0 {
                    cursor_y += body_gap;
                }
                let baseline_y = cursor_y + line.ascent.ceil() as i32;
                paint_line_glyphs(
                    &mut pixels,
                    width,
                    font,
                    line,
                    size,
                    text_x,
                    baseline_y,
                    GlyphClip {
                        left: clip_left,
                        top: clip_top,
                        right: clip_right,
                        bottom: clip_bottom,
                    },
                    rgb,
                );
                cursor_y += line_height(line, size);
            }
            if !lines.is_empty() {
                cursor_y += gap_after;
            }
        };
        paint_lines(
            &title_lines,
            title_size,
            [title_rgba[0], title_rgba[1], title_rgba[2]],
            line_gap,
        );
        paint_lines(
            &body_lines,
            body_size,
            [body_rgba[0], body_rgba[1], body_rgba[2]],
            0,
        );
    }

    (
        raster_element_on_grid(grid, dev_x, dev_y, banner_w, banner_h, pixels),
        dev_y + banner_h,
    )
}

/// Fixed broker plate shown at the top centre of every screen, locked or not,
/// while the desktop process has failed and its frozen signs may be out of
/// date.
fn build_failure_plate(grid: scene::OutputGrid, top: i32) -> RasterSceneElement {
    let scale = f32::from(u16::try_from(grid.scale_percent.max(1)).unwrap_or(100)) / 100.0;
    let px = |logical: f32| -> i32 { (logical * scale).round().max(1.0) as i32 };
    let border = px(1.0);
    let dot_size = px(8.0);
    let margin = px(16.0);
    let font_size = (13.5 * scale).clamp(8.0, 96.0);
    let font = notice_font();
    let line = font.map(|font| {
        shape_line(
            BROKER_FAILURE_PLATE_TEXT,
            std::slice::from_ref(font),
            font_size,
            Direction::LeftToRight,
            None,
        )
    });
    let text_w = line
        .as_ref()
        .map_or_else(|| px(360.0), |line| line.width.ceil() as i32);
    let max_plate_w = (grid.device_width - 2 * margin)
        .max(1)
        .min(grid.device_width.max(1));
    let max_plate_h = (grid.device_height - margin)
        .max(1)
        .min(grid.device_height.max(1));
    let plate_w = (text_w + px(36.0)).clamp(1, max_plate_w);
    let plate_h = px(28.0).clamp(1, max_plate_h);
    let dev_x = ((grid.device_width - plate_w) / 2).max(0);
    let dev_y = top.min(grid.device_height.saturating_sub(plate_h)).max(0);

    let width = plate_w as usize;
    let height = plate_h as usize;
    let panel_rgba = ShellPalette::ORIGINAL.notification.premultiplied();
    let warning_rgba = ShellStatus::ORIGINAL.warning.premultiplied();
    let text_rgba = ShellPalette::ORIGINAL.text.to_rgba();
    let mut pixels = vec![0_u8; width * height * 4];
    for pixel in pixels.as_chunks_mut::<4>().0 {
        *pixel = panel_rgba;
    }

    let size = (plate_w, plate_h);
    fill_raster_rect(&mut pixels, size, [0, 0, plate_w, border], warning_rgba);
    fill_raster_rect(
        &mut pixels,
        size,
        [0, plate_h - border, plate_w, plate_h],
        warning_rgba,
    );
    fill_raster_rect(&mut pixels, size, [0, 0, border, plate_h], warning_rgba);
    fill_raster_rect(
        &mut pixels,
        size,
        [plate_w - border, 0, plate_w, plate_h],
        warning_rgba,
    );

    let dot_left = px(10.0);
    let dot_top = (plate_h - dot_size) / 2;
    let radius = f32::from(u16::try_from(dot_size).unwrap_or(8)) * 0.5;
    let center_x = dot_left as f32 + radius;
    let center_y = dot_top as f32 + radius;
    let radius_sq = radius * radius;
    for y in dot_top.max(border)..(dot_top + dot_size).min(plate_h - border) {
        let dy = y as f32 + 0.5 - center_y;
        let row = (y as usize) * width * 4;
        for x in dot_left.max(border)..(dot_left + dot_size).min(plate_w - border) {
            let dx = x as f32 + 0.5 - center_x;
            if dx * dx + dy * dy <= radius_sq {
                let offset = row + (x as usize) * 4;
                pixels[offset..offset + 4].copy_from_slice(&warning_rgba);
            }
        }
    }

    if let (Some(font), Some(line)) = (font, line.as_ref()) {
        let text_x = px(26.0);
        let text_h = line_height(line, font_size);
        let text_top = ((plate_h - text_h) / 2).max(border);
        let baseline_y = text_top + line.ascent.ceil() as i32;
        paint_line_glyphs(
            &mut pixels,
            width,
            font,
            line,
            font_size,
            text_x,
            baseline_y,
            GlyphClip {
                left: border.min(plate_w),
                top: border.min(plate_h),
                right: (plate_w - border).max(border.min(plate_w)),
                bottom: (plate_h - border).max(border.min(plate_h)),
            },
            [text_rgba[0], text_rgba[1], text_rgba[2]],
        );
    }

    raster_element_on_grid(grid, dev_x, dev_y, plate_w, plate_h, pixels)
}

pub(super) struct PendingDesktopRecovery {
    failed_pid: u32,
    start: Option<DesktopRecoveryStart>,
    result: Option<mpsc::Receiver<Result<PreparedDesktopRecovery>>>,
}

struct DesktopRecoveryStart {
    namespace: OwnedFd,
    deadline: OperationDeadline,
    before: DesktopState,
    path: PathBuf,
    session: ApplicationSession,
    catalog: RepositoryCatalog,
    group: Option<PathBuf>,
    arguments: Vec<String>,
    export_epoch: u64,
}

struct PreparedDesktopRecovery {
    worker: DesktopWorker,
    before: DesktopState,
    restored: DesktopState,
    deadline: OperationDeadline,
}

impl Runtime {
    /// Records that a live desktop generation was restored or reloaded outside
    /// automatic recovery (for example via Super+W or display rollback),
    /// clearing any fallback notice and resetting the burst retry budget.
    pub(super) fn desktop_generation_recovered_externally(&mut self) {
        self.desktop_recovery = None;
        self.desktop_recovery_state.attempts_in_burst = 0;
        self.desktop_recovery_state.last_recovered_at = None;
        self.clear_desktop_recovery_notice();
        self.settle_failure_plate();
    }

    /// Synchronises the fixed broker failure plate with whether the desktop
    /// process has failed. Reading `desktop_error` in this one place covers
    /// every path that sets or clears it.
    pub(in crate::compositor) fn settle_failure_plate(&mut self) {
        let active = self.wayland.desktop_error.is_some();
        if self.desktop_recovery_state.failure_plate == active {
            return;
        }
        self.desktop_recovery_state.failure_plate = active;
        self.desktop_recovery_state.notice_revision =
            self.desktop_recovery_state.notice_revision.wrapping_add(1);
        self.desktop_recovery_state.notice_cache.clear();
        self.damage_all_outputs();
    }

    pub(in crate::compositor) fn rendering_blocked_by_lock(&self) -> bool {
        self.desktop_recovery_state
            .rendering_blocked_by_lock(&self.wayland)
    }

    pub(super) fn show_desktop_recovery_notice(&mut self) {
        // Never allow a failed generation behind a lock screen to lose lock
        // protection or paint unlocked content when automatic recovery stops.
        self.keep_session_locked();
        if self.desktop_recovery_state.notice_active {
            return;
        }
        self.desktop_recovery_state.notice_active = true;
        self.desktop_recovery_state.notice_revision =
            self.desktop_recovery_state.notice_revision.wrapping_add(1);
        self.desktop_recovery_state.notice_cache.clear();
        self.redraw_all();
    }

    pub(super) fn clear_desktop_recovery_notice(&mut self) {
        if !self.desktop_recovery_state.notice_active {
            return;
        }
        self.desktop_recovery_state.notice_active = false;
        self.desktop_recovery_state.notice_revision =
            self.desktop_recovery_state.notice_revision.wrapping_add(1);
        self.desktop_recovery_state.notice_cache.clear();
        self.damage_all_outputs();
    }

    pub(super) fn begin_desktop_recovery(&mut self) {
        // Display rollback may already have restored the worker synchronously
        // while handling its failure. Never stop that healthy replacement.
        if self.wayland.desktop_error.is_none()
            || self.desktop_recovery.is_some()
            || !self.running.load(Ordering::Acquire)
        {
            return;
        }
        // Defer automatic recovery while a display trial rollback, VT pause,
        // or explicit reload already owns generation replacement.
        if self.display_trial.is_some()
            || self.input_suspended
            || self.reload_pending.is_some()
            || self.reload_preparing.is_some()
        {
            self.keep_session_locked();
            return;
        }
        let now = crate::clock::behaviour();
        if self
            .desktop_recovery_state
            .last_recovered_at
            .is_some_and(|recovered_at| {
                now.saturating_duration_since(recovered_at) >= DESKTOP_RECOVERY_STABLE_WINDOW
            })
        {
            self.desktop_recovery_state.attempts_in_burst = 0;
            self.desktop_recovery_state.last_recovered_at = None;
        }
        let Some(arguments) = self.wayland.desktop.manifest.recovery_arguments.clone() else {
            self.show_desktop_recovery_notice();
            return;
        };
        let Some(failed_pid) = self.wayland.desktop.worker_identity() else {
            self.show_desktop_recovery_notice();
            return;
        };
        if self.desktop_recovery_state.attempts_in_burst >= MAX_AUTOMATIC_DESKTOP_RECOVERIES {
            error!(
                event = "desktop_recovery_exhausted",
                attempts = self.desktop_recovery_state.attempts_in_burst,
                "automatic recovery stopped after repeated failures; broker resources and applications remain alive; press Super+W to reload the desktop"
            );
            self.show_desktop_recovery_notice();
            return;
        }
        let prepare = (|| -> Result<_> {
            let namespace = self.broker_mount_namespace.try_clone()?;
            let deadline = begin_generation_reload_transaction(&self.application_session)?;
            Ok((namespace, deadline))
        })();
        let (namespace, deadline) = match prepare {
            Ok(prepared) => prepared,
            Err(error) => {
                error!(event = "desktop_recovery_failed", error = %format_args!("{error:#}"));
                self.show_desktop_recovery_notice();
                return;
            }
        };
        self.close_active_desktop_service_requests();
        let before = match self.desktop_snapshot_for_restore() {
            Ok(before) => before,
            Err(error) => {
                error!(event = "desktop_recovery_failed", error = %format_args!("{error:#}"));
                self.show_desktop_recovery_notice();
                return;
            }
        };
        let path = self.wayland.desktop.path.clone();
        let session = self.application_session.clone();
        let catalog = self.repository_catalog.clone();
        let group = self
            .login_session
            .as_ref()
            .map(|login| login.generation_cgroup_procs().to_path_buf());
        self.wayland.desktop.stop_for_recovery();
        self.desktop_recovery = Some(PendingDesktopRecovery {
            failed_pid,
            start: Some(DesktopRecoveryStart {
                namespace,
                deadline,
                before,
                path,
                session,
                catalog,
                group,
                arguments,
                export_epoch: self.wayland.desktop.runtime_export_epoch(),
            }),
            result: None,
        });
        info!(event = "desktop_recovery_started", failed_pid);
    }

    pub(super) fn maintain_desktop_recovery(&mut self) {
        self.settle_failure_plate();
        let Some(mut pending) = self.desktop_recovery.take() else {
            if self.wayland.desktop_error.is_some() && !self.desktop_recovery_state.notice_active {
                self.begin_desktop_recovery();
            }
            return;
        };
        if self.wayland.desktop.worker_identity() != Some(pending.failed_pid)
            || self.wayland.desktop_error.is_none()
            || !self.running.load(Ordering::Acquire)
        {
            return;
        }
        if let Some(start) = pending.start.take() {
            match self.wayland.desktop.try_wait() {
                Ok(Some(_)) => {}
                Ok(None) if !start.deadline.expired() => {
                    pending.start = Some(start);
                    self.desktop_recovery = Some(pending);
                    return;
                }
                outcome => {
                    error!(
                        event = "desktop_recovery_failed",
                        ?outcome,
                        "the failed desktop worker did not exit before recovery's deadline"
                    );
                    self.show_desktop_recovery_notice();
                    return;
                }
            }
            // Only a confirmed exit allows recovery to write preferences:
            // nothing in the failed worker can overwrite them afterward.
            let (sender, result) = mpsc::sync_channel(1);
            let started = thread::Builder::new()
                .name("desktop-recovery".into())
                .spawn(move || {
                    let DesktopRecoveryStart {
                        namespace,
                        deadline,
                        before,
                        path,
                        session,
                        catalog,
                        group,
                        arguments,
                        export_epoch,
                    } = start;
                    let prepared = (|| -> Result<_> {
                        let mut worker = DesktopWorker::start_with_arguments(
                            &path,
                            &session,
                            namespace.as_raw_fd(),
                            group.as_deref(),
                            Some(&deadline),
                            &arguments,
                        )?;
                        worker.expect_runtime_export_epoch(export_epoch);
                        let restored =
                            worker.restore_with_deadline(&before, &catalog, Some(&deadline))?;
                        Ok(PreparedDesktopRecovery {
                            worker,
                            before,
                            restored,
                            deadline,
                        })
                    })();
                    let _ = sender.send(prepared);
                });
            if let Err(error) = started {
                error!(event = "desktop_recovery_failed", %error);
                self.show_desktop_recovery_notice();
                return;
            }
            pending.result = Some(result);
        }
        let prepared = match pending
            .result
            .as_ref()
            .expect("recovery preparation was started")
            .try_recv()
        {
            Ok(prepared) => prepared,
            Err(mpsc::TryRecvError::Empty) => {
                self.desktop_recovery = Some(pending);
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow!("desktop recovery worker stopped without answering"))
            }
        };
        let result = prepared.and_then(|prepared| self.commit_desktop_recovery(prepared));
        if let Err(error) = result {
            error!(event = "desktop_recovery_failed", error = %format_args!("{error:#}"),
                "automatic recovery stopped; broker resources and applications remain alive");
            self.show_desktop_recovery_notice();
        }
    }

    fn commit_desktop_recovery(&mut self, prepared: PreparedDesktopRecovery) -> Result<()> {
        let PreparedDesktopRecovery {
            mut worker,
            before,
            restored,
            deadline,
        } = prepared;
        deadline.check("commit desktop recovery")?;
        ensure!(
            worker.manifest.build_id == self.wayland.desktop.manifest.build_id
                && worker.manifest.applications == self.wayland.desktop.manifest.applications
                && worker.manifest.repository_application_environment
                    == self
                        .wayland
                        .desktop
                        .manifest
                        .repository_application_environment,
            "a recovery worker must preserve its generation's application registry"
        );
        let current = self.wayland.desktop_snapshot_for_generation();
        // Changes to outputs, locking or retained pixels during preparation
        // must be restored before this worker can become the active desktop.
        if current.outputs != before.outputs
            || current.displays != before.displays
            || current.power.lock_required != before.power.lock_required
            || current.appearance.held_desktop_frame != before.appearance.held_desktop_frame
        {
            let catalog = self.repository_catalog.clone();
            let (sender, result) = mpsc::sync_channel(1);
            let failed_pid = self.wayland.desktop.pid();
            thread::Builder::new()
                .name("desktop-recovery-restore".into())
                .spawn(move || {
                    let restored =
                        worker.restore_with_deadline(&current, &catalog, Some(&deadline));
                    let prepared = restored.map(|restored| PreparedDesktopRecovery {
                        worker,
                        before: current,
                        restored,
                        deadline,
                    });
                    let _ = sender.send(prepared);
                })
                .context("refresh the recovery worker's canonical state")?;
            self.desktop_recovery = Some(PendingDesktopRecovery {
                failed_pid,
                start: None,
                result: Some(result),
            });
            return Ok(());
        }
        let migrated = self.prepare_gpu_migration(&before, restored)?;
        self.validate_restored_held_desktop(&before, &migrated)?;
        let fitted = self.answer_against_current_desktop(&before, migrated);
        let pointer_policy = self.wayland.desktop.manifest.policy.pointer;
        let pointer_before = self.input.apply_pointer_policy_transactionally(
            &mut self.session,
            worker.manifest.policy.pointer,
        )?;
        if let Err(error) = self.apply_keyboard_if_changed(worker.keyboard_after_restore()) {
            self.input.restore_pointer_device_settings(
                &mut self.session,
                pointer_before,
                pointer_policy,
            )?;
            return Err(error);
        }
        self.prepare_held_desktop_transition(fitted.state.appearance.held_desktop_frame)?;
        if let Err(error) =
            worker.commit_runtime_exports(self.wayland.desktop.runtime_export_epoch())
        {
            self.rollback_restored_held_desktop_transition();
            let keyboard = self
                .apply_keyboard_if_changed(&self.wayland.desktop.keyboard_after_restore().clone());
            let pointer = self.input.restore_pointer_device_settings(
                &mut self.session,
                pointer_before,
                pointer_policy,
            );
            keyboard.context("restore keyboard after failed recovery publication")?;
            pointer.context("restore pointer after failed recovery publication")?;
            return Err(error);
        }
        self.apply_desktop_state_with_resources(
            &fitted.state,
            &fitted.drawn_unseen,
            &mut PreparedPreferenceWrite::untagged(),
            &mut PreparedExecutableResponse::empty(),
        );
        self.desktop_store.generation_restored();
        self.finish_held_desktop_response();
        let new_pid = worker.pid();
        let previous = std::mem::replace(&mut self.wayland.desktop, worker);
        drop(previous);
        self.wayland.desktop_error = None;
        self.wayland.desktop_failure_shape = None;
        self.desktop_recovery_state.attempts_in_burst = self
            .desktop_recovery_state
            .attempts_in_burst
            .saturating_add(1);
        self.desktop_recovery_state.last_recovered_at = Some(crate::clock::behaviour());
        self.clear_desktop_recovery_notice();
        self.settle_failure_plate();
        // A preview approval for the failed worker must not approve its
        // replacement merely because it runs the same executable.
        self.active_generation.activation_token = Uuid::new_v4().to_string();
        self.reconcile_active_desktop_state()?;
        self.wayland.rearm_active_toplevel_drag();
        self.forward_pending_window_move();
        info!(
            event = "desktop_recovery_succeeded",
            new_pid,
            attempts = self.desktop_recovery_state.attempts_in_burst,
            "desktop worker replaced; every application and client was preserved"
        );
        Ok(())
    }
}
