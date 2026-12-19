use super::*;
pub(super) use seeddesk_shell_paint::raster::*;
#[cfg(test)]
use seeddesk_ui::text_layout;
use seeddesk_ui::text_layout::LineLayout;

/// Draws a text line as a cached image (falling back to `push_text` coverage runs when images are
/// disallowed).
/// Records raster placement among back-to-front solids, converted to the protocol's front-to-back
/// insertion index after composition.
pub(super) fn push_label(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    font: ShellFont,
    text: &str,
    x: i32,
    y: i32,
    rgba: [u8; 4],
) {
    let line = shell_line(font, text);
    let highlight = shown_text::record_line(&line, (text, None), (x, y), scene.solids.len());
    push_text_highlight(scene.solids, grid, &highlight);
    if !scene.images {
        lay_text_line(scene.solids, grid, font, &line, x, y, rgba);
        return;
    }
    let Some(raster) = text_raster(font, text, rgba, grid) else {
        return;
    };
    if !place_label(scene, grid, &raster, x, y) {
        lay_text_line(scene.solids, grid, font, &line, x, y, rgba);
    }
}

/// Lays the selection the person made of a line behind it, before its
/// glyphs are laid ([`shown_text`]).
pub(super) fn push_text_highlight(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    highlight: &[Rect],
) {
    if highlight.is_empty() {
        return;
    }
    let theme = shell_theme();
    let look = field_look();
    for rectangle in highlight {
        seeddesk_ui::appearance::skin::field::selection(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(*rectangle),
            &look,
        );
    }
}

/// Like `push_label` for a pre-shaped `line` (using `line_raster` or coverage fallback); `text` is
/// what `line` was shaped from and `whole` is the untruncated copy text.
pub(super) fn push_label_line(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    font: ShellFont,
    line: &Arc<LineLayout>,
    (text, whole): (&str, Option<&str>),
    (x, y): (i32, i32),
    rgba: [u8; 4],
) {
    let highlight = shown_text::record_line(line, (text, whole), (x, y), scene.solids.len());
    push_text_highlight(scene.solids, grid, &highlight);
    if !scene.images {
        lay_text_line(scene.solids, grid, font, line, x, y, rgba);
        return;
    }
    let Some(raster) = line_raster(font, line, rgba, grid) else {
        return;
    };
    if !place_label(scene, grid, &raster, x, y) {
        lay_text_line(scene.solids, grid, font, line, x, y, rgba);
    }
}

/// Places one line's image with its logical top-left at `(x, y)`, answering
/// whether it stood wholly on the display.
fn place_label(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    raster: &TextRaster,
    x: i32,
    y: i32,
) -> bool {
    let rectangle = grid.device_rect(
        grid.device_x(x) + raster.left,
        grid.device_y(y) + raster.top,
        i32::try_from(raster.image.width).expect("bounded raster width fits i32"),
        i32::try_from(raster.image.height).expect("bounded raster height fits i32"),
    );
    if !rectangle.fits(grid.output) {
        // Bar layout normally leaves ample bearing room. Should a future label
        // reach an output edge, retaining the established clipped-run path is
        // preferable to rejecting the generation's whole response.
        return false;
    }
    scene.rasters.push(PendingRasterSceneElement::new(
        scene.solids.len(),
        rectangle,
        Arc::clone(&raster.image),
        false,
    ));
    true
}

/// [`push_label`] for a label centered across a box, exactly where
/// [`push_centered_text`] would have laid its coverage runs.
pub(super) fn push_centered_label(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    font: ShellFont,
    text: &str,
    area: Rect,
    y: i32,
    rgba: [u8; 4],
) {
    let width = text_width(font, text);
    if width > area.width || y < area.y || y + font.line_height > area.bottom() {
        return;
    }
    push_label(
        scene,
        grid,
        font,
        text,
        area.x + (area.width - width) / 2,
        y,
        rgba,
    );
}

/// Places a program's single cached-texture icon in its reserved square, falling back to vector
/// rectangles if images are disallowed, missing, or clip off-display.
pub(super) fn push_program_picture(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    box_rectangle: Rect,
    picture: &ProgramPicture,
) {
    let width = grid.device_x(box_rectangle.right()) - grid.device_x(box_rectangle.x);
    let height = grid.device_y(box_rectangle.bottom()) - grid.device_y(box_rectangle.y);
    let size = i32::try_from(picture.size).expect("a mark size fits i32");
    let left = grid.device_x(box_rectangle.x) + (width - size) / 2;
    let top = grid.device_y(box_rectangle.y) + (height - size) / 2;
    let rectangle = grid.device_rect(left, top, size, size);
    let placed = picture
        .image()
        .filter(|_| scene.images && rectangle.fits(grid.output))
        .map(Arc::clone);
    let Some(image) = placed else {
        push_device_picture(scene.solids, grid, box_rectangle, picture, 100);
        return;
    };
    scene.rasters.push(PendingRasterSceneElement::new(
        scene.solids.len(),
        rectangle,
        image,
        false,
    ));
}

/// The device edge of the square the account picture fills in `area`, a
/// logical square, or nothing when the square has no pixels.
pub(super) fn account_picture_edge(grid: OutputGrid, area: Rect) -> Option<u32> {
    let width = grid.device_x(area.right()) - grid.device_x(area.x);
    let height = grid.device_y(area.bottom()) - grid.device_y(area.y);
    u32::try_from(width.min(height))
        .ok()
        .filter(|edge| *edge > 0)
}

/// Whether the account has a picture this surface can place in `area`. The
/// name beside it makes room for the square only then.
pub(super) fn account_picture_shown(grid: OutputGrid, area: Rect, images: bool) -> bool {
    images
        && account_picture_edge(grid, area)
            .and_then(account_profile_picture)
            .is_some()
}

/// Places the signed-in account's pre-fitted cached picture in `area` (single texture); omits it if
/// images are disallowed or off-display, since no vector fallback exists.
pub(super) fn push_account_picture(scene: &mut SceneLayers<'_>, grid: OutputGrid, area: Rect) {
    if !scene.images {
        return;
    }
    let Some(edge) = account_picture_edge(grid, area) else {
        return;
    };
    let Some(image) = account_profile_picture(edge) else {
        return;
    };
    let side = i32::try_from(edge).expect("a bounded picture edge fits i32");
    let rectangle = grid.device_rect(grid.device_x(area.x), grid.device_y(area.y), side, side);
    if !rectangle.fits(grid.output) {
        return;
    }
    scene.rasters.push(PendingRasterSceneElement::new(
        scene.solids.len(),
        rectangle,
        image,
        false,
    ));
}

/// Draws one line of text with its top-left corner at the logical desktop
/// point `(x, y)`, rasterized at `grid`'s device resolution.
pub(super) fn push_text(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    font: ShellFont,
    text: &str,
    x: i32,
    y: i32,
    rgba: [u8; 4],
) {
    let line = shell_line(font, text);
    push_text_line(elements, grid, font, &line, (text, None), (x, y), rgba);
}

/// [`push_text`] for a line already shaped from `text`, such as one row of a
/// wrapped paragraph; `whole` is what a copy of it takes when it stands
/// shortened.
pub(super) fn push_text_line(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    font: ShellFont,
    line: &Arc<LineLayout>,
    (text, whole): (&str, Option<&str>),
    (x, y): (i32, i32),
    rgba: [u8; 4],
) {
    let highlight = shown_text::record_line(line, (text, whole), (x, y), elements.len());
    push_text_highlight(elements, grid, &highlight);
    lay_text_line(elements, grid, font, line, x, y, rgba);
}

#[cfg(test)]
#[path = "raster_tests.rs"]
mod tests;

#[cfg(test)]
pub(super) use seeddesk_shell_paint::primitives::blend_premultiplied_pixel;

pub(super) use seeddesk_shell_paint::primitives::lay_text_line;

pub(super) use seeddesk_shell_paint::primitives::coverage_nibble;
