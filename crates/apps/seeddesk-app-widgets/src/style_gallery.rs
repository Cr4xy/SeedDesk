//! Deterministic picture fixtures shared by apps and the style gallery.

use seeddesk_app_drawing::canvas as gallery_canvas; // style-gallery: theme
use seeddesk_ui::appearance::theme::probe as gallery_theme; // style-gallery: theme
use seeddesk_ui::appearance::{self, Snapshot, TextSize};

struct Restore(Snapshot);
impl Drop for Restore {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

/// Paint a small ordinary-test sample, or all checked sizes and high contrast
/// when pictures were requested. Each callback starts from Original defaults,
/// under the theme the gallery's `select_theme` chose for its pictures.
pub fn profiles(mut paint: impl FnMut(&str)) {
    let _restore = Restore(appearance::current());
    let pictures = std::env::var_os(crate::frame_png::DIRECTORY).is_some();
    let _trusted = pictures.then(gallery_canvas::track_trusted_masks); // style-gallery: theme
    let checked = TextSize::CHECKED
        .map(|size| (size, false))
        .into_iter()
        .chain([(TextSize::STANDARD, true)]);
    let checked = gallery_theme::style_gallery_profiles(checked); // style-gallery: theme
    for (size, contrast) in checked {
        if !pictures && (size != TextSize::STANDARD || contrast) {
            continue;
        }
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        snapshot.preferences.high_contrast = contrast;
        let snapshot = gallery_theme::style_gallery(snapshot); // style-gallery: theme
        appearance::adopt(snapshot);
        paint(&format!(
            "text-{}{}",
            size.percent(),
            if contrast { "-contrast" } else { "" }
        ));
    }
}

/// Keep a named fixture through the ordinary frame PNG encoder. Labels use
/// only filename characters, and are stable between revisions.
pub fn keep(label: &str, bytes: &[u8], width: i32, height: i32) {
    let Some(directory) = std::env::var_os(crate::frame_png::DIRECTORY) else {
        return;
    };
    assert!(label
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')));
    let directory = std::path::Path::new(&directory);
    assert!(
        directory.is_absolute(),
        "picture directory must be absolute"
    );
    std::fs::create_dir_all(directory).expect("create gallery directory");
    let png_path = directory.join(format!("{label}.png"));
    crate::frame_png::write(bytes, width, height, &png_path).expect("keep gallery fixture");
    gallery_canvas::keep_trusted_mask(&png_path, bytes, width, height); // style-gallery: theme
}
