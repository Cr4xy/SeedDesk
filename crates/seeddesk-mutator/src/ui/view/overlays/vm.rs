use super::*;
#[cfg(test)]
use crate::themed;
use crate::themed_metric;

pub(crate) fn vm_screen_header_height() -> i32 {
    themed_metric(|spacing| spacing.overlays.vm_screen_header_height)
}
pub(crate) const VM_SCREEN_PADDING: i32 = 24;
pub(crate) fn vm_screen_picture_top() -> i32 {
    themed_metric(|spacing| spacing.overlays.vm_screen_picture_top)
}
const VM_SCREEN_NOTICE_INSET: i32 = 12;
const VM_SCREEN_NOTICE_TEXT_INSET: i32 = 12;
#[cfg(test)]
pub(crate) fn vm_screen_notice_color() -> Color {
    themed(|palette| palette.overlays.vm_screen_notice)
}
#[cfg(test)]
pub(crate) fn vm_screen_heading_baseline() -> i32 {
    themed_metric(|spacing| spacing.overlays.vm_screen_heading_baseline)
}
/// What the guest's screen is drawn on before its first picture arrives, and
/// what surrounds a picture whose shape does not fill the box.
#[cfg(test)]
pub(crate) fn vm_screen_backing_color() -> Color {
    themed(|palette| palette.overlays.vm_screen_backing)
}
pub(crate) struct VmScreenLayout {
    /// The whole top-level window. Retaining this in the layout makes the
    /// bounds relationship explicit and keeps tiny-size tests straightforward.
    pub(crate) window: Area,
    /// The box the guest's screen is drawn inside, before its own shape is
    /// fitted into it.
    pub(crate) picture: Area,
}

pub(crate) fn vm_screen_layout(width: u32, height: u32) -> VmScreenLayout {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let window = Area {
        x: 0,
        y: 0,
        width: width.max(1),
        height: height.max(1),
    };
    let picture_top = window.y + vm_screen_picture_top().min(window.height);
    let picture_bottom = window
        .y
        .saturating_add(window.height)
        .saturating_sub(VM_SCREEN_PADDING)
        .max(picture_top);
    VmScreenLayout {
        window,
        picture: Area {
            x: window.x + VM_SCREEN_PADDING,
            y: picture_top,
            width: window.width.saturating_sub(VM_SCREEN_PADDING * 2).max(1),
            height: picture_bottom - picture_top,
        },
    }
}

impl VmScreenLayout {
    /// Largest centered box matching the image's aspect ratio inside `self.picture`; never
    /// stretched to fill the window so guest UI layout remains judgeable.
    pub(crate) fn fitted_picture(&self, image: &Thumbnail) -> Option<Area> {
        if self.picture.width <= 0 || self.picture.height <= 0 {
            return None;
        }
        let (width, height) = fitted_size(
            image.width,
            image.height,
            self.picture.width,
            self.picture.height,
        )
        .ok()?;
        Some(Area {
            x: self.picture.x + (self.picture.width - width) / 2,
            y: self.picture.y + (self.picture.height - height) / 2,
            width,
            height,
        })
    }

    /// Notice box centered along the bottom inside `self.picture` and clamped to its width,
    /// minimizing occlusion and preventing the picture from shifting when notices appear.
    pub(crate) fn notice(&self, text_width: i32) -> Option<Area> {
        let theme = mutator_theme();
        let room = self
            .picture
            .width
            .saturating_sub(VM_SCREEN_NOTICE_INSET * 2);
        let height = theme.metric(theme.spacing().overlays.vm_screen_notice_height);
        if room <= VM_SCREEN_NOTICE_TEXT_INSET * 2
            || self.picture.height < height + VM_SCREEN_NOTICE_INSET * 2
        {
            return None;
        }
        let width = text_width
            .saturating_add(VM_SCREEN_NOTICE_TEXT_INSET * 2)
            .clamp(1, room);
        Some(Area {
            x: self.picture.x + (self.picture.width - width) / 2,
            y: self.picture.y + self.picture.height - VM_SCREEN_NOTICE_INSET - height,
            width,
            height,
        })
    }
}

/// Draws the read-only VM screen viewer (draggable title band, aspect-fitted guest screen, optional
/// bottom notice); input routing returns no target over the picture so clicks never reach the
/// guest.
pub(crate) fn render_vm_screen_window(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    panel: &VmScreenPanel,
    maximized: bool,
    hovered_window_control: Option<WindowControl>,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().overlays;
    let spacing = &theme.spacing().overlays;
    let header_height = theme.metric(spacing.vm_screen_header_height);
    fill(canvas, theme.color(palette.window.background));
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    skins::on(canvas).title_bar(
        Area {
            x: 0,
            y: 0,
            width: pixel_width,
            height: header_height,
        },
        &looks::overlays::vm_screen_band(),
        &[],
    );
    let layout = vm_screen_layout(width, height);
    let window = layout.window;
    let left = window.x + VM_SCREEN_PADDING;
    let controls = WINDOW_CONTROL_SIZE * 3 + WINDOW_CONTROL_GAP * 2 + HEADER_ACTION_RIGHT;
    let heading_width = window
        .width
        .saturating_sub(VM_SCREEN_PADDING)
        .saturating_sub(controls);
    draw_fitted_text(
        canvas,
        font,
        left,
        window.y + theme.metric(spacing.vm_screen_heading_baseline),
        &panel.title,
        heading_width,
        theme.text(typography.vm_screen_heading),
        theme.color(palette.overlays.vm_screen_heading),
    );
    // The whole box the picture may stand in is filled first, so a screen
    // whose shape leaves margins reads as a screen inside a frame rather than
    // as a window with a hole in it.
    if layout.picture.width > 0 && layout.picture.height > 0 {
        fill_rect(
            canvas,
            layout.picture.x,
            layout.picture.y,
            layout.picture.width,
            layout.picture.height,
            theme.color(palette.overlays.vm_screen_backing),
        );
    }
    if let Some((image, _)) = &panel.picture {
        if let Some(area) = layout.fitted_picture(image) {
            draw_picture_thumbnail(
                canvas,
                area.x,
                area.y,
                area.width,
                area.height,
                image,
                area.y,
                area.y + area.height,
            );
        }
    }
    if let Some(status) = &panel.status {
        let size = theme.text(typography.vm_screen_notice);
        let room = layout
            .picture
            .width
            .saturating_sub((VM_SCREEN_NOTICE_INSET + VM_SCREEN_NOTICE_TEXT_INSET) * 2);
        let text = fit_text_prefix(font, status, room, size);
        let measured = text_width(font, &text, size).ceil() as i32;
        if let Some(notice) = layout.notice(measured) {
            skins::on(canvas).popup(
                notice,
                &looks::overlays::vm_screen_notice(theme.color(palette.overlays.vm_screen_notice)),
            );
            draw_text(
                canvas,
                font,
                notice.x + VM_SCREEN_NOTICE_TEXT_INSET,
                notice.y + theme.metric(spacing.vm_screen_notice_baseline),
                &text,
                size,
                theme.color(if panel.failure.is_some() {
                    palette.overlays.vm_screen_failure
                } else {
                    palette.overlays.vm_screen_notice_text
                }),
            );
        }
    }
    render_window_controls_state(
        canvas,
        pixel_width,
        maximized,
        hovered_window_control,
        header_height,
    );
}
