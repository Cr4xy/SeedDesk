use super::*;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use std::path::PathBuf;

pub(crate) const PICTURE_VIEWER_CARD_MAX_WIDTH: i32 = 1600;
const PICTURE_VIEWER_CARD_MAX_HEIGHT: i32 = 1080;
const PICTURE_VIEWER_MARGIN: i32 = 24;
const PICTURE_VIEWER_PADDING: i32 = 24;
/// One conversation picture raised over the chat at its fitted drawing
/// resolution. It is bound to the chat by durable identity so a sidebar
/// reorder can never put one chat's picture over another chat's words.
pub(crate) struct PictureViewer {
    pub(crate) chat: String,
    /// The attachment the picture was read from, which is what the card's
    /// menu copies: the file itself, not the pixels decoded for drawing.
    pub(crate) picture: PathBuf,
    /// Linked files need not belong to the private attachment store.
    pub(crate) linked: bool,
    pub(crate) image: Thumbnail,
    pub(crate) decoded_area: (u32, u32),
}

impl PictureViewer {
    pub(crate) fn retained_bytes(&self) -> usize {
        mem::size_of::<Self>()
            .saturating_add(self.chat.capacity())
            .saturating_add(self.picture.capacity())
            .saturating_add(self.image.rgb.capacity())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PictureMenuItem {
    /// Put the picture itself on the clipboard: the image any other program
    /// pastes, and the attachment this window's own message field pastes.
    Copy,
}

impl PictureMenuItem {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Copy => panel_text("p0755"),
        }
    }

    pub(crate) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Copy => "copy",
        }
    }
}

pub(crate) const PICTURE_MENU_ITEMS: [PictureMenuItem; 1] = [PictureMenuItem::Copy];

/// Picture context menu keyed by resolved attachment path rather than screen position, because the
/// conversation can grow and scroll underneath an open menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PictureMenu {
    pub(crate) chat: String,
    pub(crate) picture: PathBuf,
    pub(crate) linked: bool,
    pub(crate) at: (i32, i32),
}

impl PictureMenu {
    pub(crate) fn retained_bytes(&self) -> usize {
        mem::size_of::<Self>()
            .saturating_add(self.chat.capacity())
            .saturating_add(self.picture.capacity())
    }
}

pub(crate) struct PictureMenuLayout {
    pub(crate) card: Area,
    pub(crate) items: Vec<(PictureMenuItem, Area)>,
}

pub(crate) fn picture_menu_layout(
    menu: &PictureMenu,
    width: u32,
    height: u32,
) -> PictureMenuLayout {
    let (card, items) = popup_menu_layout(
        menu.at,
        &PICTURE_MENU_ITEMS,
        seeddesk_ui::appearance::metric(170),
        width,
        height,
    );
    PictureMenuLayout { card, items }
}

pub(crate) fn picture_menu_target(
    menu: &PictureMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<PictureMenuItem> {
    popup_menu_item_at(picture_menu_layout(menu, width, height).items, position)
}

pub(crate) fn picture_menu_press(
    menu: &PictureMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> ClickTarget {
    match picture_menu_target(menu, position, width, height) {
        Some(item) => ClickTarget::PictureMenu(item),
        None => ClickTarget::ClosePictureMenu,
    }
}

pub(in crate::ui::view) fn render_picture_menu(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    menu: &PictureMenu,
    hovered: Option<PictureMenuItem>,
) {
    let layout = picture_menu_layout(menu, width, height);
    render_popup_menu(
        canvas,
        font,
        layout.card,
        &layout.items,
        hovered,
        PictureMenuItem::label,
    );
}

/// Human-readable age shown only in the viewer once a VM screen picture stops keeping up, so
/// durations under 1s clamp to 1 second.
pub(crate) fn vm_screen_age_phrase(age: Duration) -> String {
    let seconds = age.as_secs();
    if seconds < 60 {
        return panel_format("p0756", &[("value0", &format!("{}", seconds.max(1)))]);
    }
    match seconds / 60 {
        1 => panel_text("p0757").to_owned(),
        minutes if minutes < 60 => panel_format("p0758", &[("minutes", &format!("{}", minutes))]),
        _ => panel_text("p0759").to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PictureViewerLayout {
    pub(crate) card: Area,
    picture: Area,
}

pub(crate) fn picture_viewer_layout(sidebar: i32, width: u32, height: u32) -> PictureViewerLayout {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let content_width = width.saturating_sub(sidebar).max(1);
    let card_width = content_width
        .saturating_sub(PICTURE_VIEWER_MARGIN * 2)
        .clamp(1, PICTURE_VIEWER_CARD_MAX_WIDTH);
    let card_height = height
        .saturating_sub(PICTURE_VIEWER_MARGIN * 2)
        .clamp(1, PICTURE_VIEWER_CARD_MAX_HEIGHT);
    let card = Area {
        x: sidebar + (content_width - card_width) / 2,
        y: ((height - card_height) / 2).max(0),
        width: card_width,
        height: card_height,
    };
    let theme = mutator_theme();
    let picture_top = theme
        .metric(theme.spacing().overlays.picture_viewer_picture_top)
        .min(card.height);
    PictureViewerLayout {
        card,
        picture: Area {
            x: card.x + PICTURE_VIEWER_PADDING,
            y: card.y + picture_top,
            width: card.width.saturating_sub(PICTURE_VIEWER_PADDING * 2).max(1),
            height: card
                .height
                .saturating_sub(picture_top + PICTURE_VIEWER_PADDING)
                .max(0),
        },
    }
}

impl PictureViewerLayout {
    pub(crate) fn drawing_area(self) -> (u32, u32) {
        (
            self.picture.width.max(1) as u32,
            self.picture.height.max(1) as u32,
        )
    }
    pub(crate) fn fitted_picture(self, image: &Thumbnail) -> Option<Area> {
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
}

pub(in crate::ui::view) fn render_picture_viewer(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    font: &Font,
    viewer: &PictureViewer,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().overlays;
    let spacing = &theme.spacing().overlays;
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        sidebar,
        0,
        pixel_width.saturating_sub(sidebar),
        pixel_height,
        theme.veil(palette.card.veil),
    );
    let layout = picture_viewer_layout(sidebar, width, height);
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::card());
    let left = card.x + PICTURE_VIEWER_PADDING;
    let text_width_limit = card.width - PICTURE_VIEWER_PADDING * 2;
    draw_fitted_text(
        canvas,
        font,
        left,
        card.y + theme.metric(spacing.picture_viewer_heading_baseline),
        panel_text("p0753"),
        text_width_limit,
        theme.text(typography.picture_viewer_heading),
        theme.color(palette.overlays.picture_viewer_heading),
    );
    draw_fitted_text(
        canvas,
        font,
        left,
        card.y + theme.metric(spacing.picture_viewer_subtitle_baseline),
        panel_text("p0754"),
        text_width_limit,
        theme.text(typography.picture_viewer_subtitle),
        theme.color(palette.overlays.picture_viewer_subtitle),
    );
    if layout.picture.width > 0 && layout.picture.height > 0 {
        fill_rect(
            canvas,
            layout.picture.x,
            layout.picture.y,
            layout.picture.width,
            layout.picture.height,
            theme.color(palette.overlays.picture_viewer_backing),
        );
    }
    if let Some(area) = layout.fitted_picture(&viewer.image) {
        draw_picture_thumbnail(
            canvas,
            area.x,
            area.y,
            area.width,
            area.height,
            &viewer.image,
            area.y,
            area.y + area.height,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_old_a_picture_is_reads_as_time_rather_than_as_a_number() {
        assert_eq!(vm_screen_age_phrase(Duration::ZERO), "1 seconds ago");
        assert_eq!(
            vm_screen_age_phrase(Duration::from_secs(5)),
            "5 seconds ago"
        );
        assert_eq!(
            vm_screen_age_phrase(Duration::from_secs(59)),
            "59 seconds ago"
        );
        assert_eq!(
            vm_screen_age_phrase(Duration::from_secs(60)),
            "a minute ago"
        );
        assert_eq!(
            vm_screen_age_phrase(Duration::from_secs(20 * 60)),
            "20 minutes ago"
        );
        assert_eq!(
            vm_screen_age_phrase(Duration::from_secs(4 * 3_600)),
            "over an hour ago"
        );
    }
}
