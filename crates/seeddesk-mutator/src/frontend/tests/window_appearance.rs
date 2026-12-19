//! The window's workers draw its pictures in the window's own appearance.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use seeddesk_ui::appearance::{self, theme, Snapshot, TextSize};

struct RestoreAppearance(Snapshot);

impl Drop for RestoreAppearance {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

/// 1x2 RGBA PNG (opaque red over transparent); encode_rgba omits alpha.
const HALF_CLEAR_PNG: &[u8] = b"\
    \x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\
    \x52\x00\x00\x00\x01\x00\x00\x00\x02\x08\x06\x00\x00\x00\x99\
    \x81\xb6\x27\x00\x00\x00\x0f\x49\x44\x41\x54\x78\xda\x63\x38\
    \x21\x27\xf7\x9f\x01\x04\x00\x0e\xce\x02\x04\xbd\x9f\x48\xfd\
    \x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82\
";

fn middle(area: Area) -> (f64, f64) {
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

/// Images decoded on worker threads (pasted, thumbnail, or opened full) must use the window's theme
/// backing and text size.
/// Worker threads otherwise only know Original's backing and the default text size.
#[test]
fn workers_draw_the_window_s_pictures_in_its_theme_and_text_size() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance(appearance::current());
    appearance::adopt(Snapshot::default());
    let original_backing = picture_backing_color();
    let default_box = PICTURE_ROWS * input_line_height() - PICTURE_INSET * 2;
    let mut chosen = Snapshot::default();
    chosen.preferences.theme = theme::ThemeName::new(theme::probe::NAME).unwrap();
    chosen.theme = Some(Arc::new(theme::probe::published()));
    chosen.preferences.text_size = TextSize::LARGEST;
    appearance::adopt(chosen);
    let backing = picture_backing_color();
    let box_height = PICTURE_ROWS * input_line_height() - PICTURE_INSET * 2;
    assert_ne!(backing, original_backing);
    assert!(box_height > default_box);
    let opaque = Color(200, 30, 30);

    let mut window = HeadlessMutator::open();
    let identity = "0000000000000000000000000000a9e1";
    let index = window.store_chat(identity);
    window.mutator.select_chat(index);
    window.focus();

    // Pasted: the clipboard reader's own thread decodes it.
    window.offer_selection(&[("image/png", HALF_CLEAR_PNG)]);
    window.hold_modifiers(Modifiers {
        ctrl: true,
        ..Modifiers::default()
    });
    window.press_key(Keysym::v, None);
    window.hold_modifiers(Modifiers::default());
    // The clipboard reader's answer reaches the window, which hands the
    // picture to its draft lane to stage.
    window.finish(crate::frontend::headless::Lane::Pastes);
    assert!(window.mutator.pending_attachment_chats.contains(identity));
    window.finish(crate::frontend::headless::Lane::Drafts);
    assert!(window.mutator.pending_attachment_chats.is_empty());
    let pasted = &window.mutator.chats[index].chat.pictures[0];
    assert_eq!(pasted.height, box_height, "a pasted picture's box");
    assert_eq!(pasted.image.pixel(0, 0), opaque);
    assert_eq!(
        pasted.image.pixel(0, pasted.image.height - 1),
        backing,
        "a pasted picture's clear pixel"
    );

    // A miniature in the conversation: the media worker decodes it.
    let attachments = tempfile::tempdir().unwrap();
    let directory = attachments
        .path()
        .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
        .join(identity);
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("agent-picture.png");
    seeddesk_atomic_file::write(&path, HALF_CLEAR_PNG).unwrap();
    assert!(window.mutator.chats[index]
        .chat
        .complete_assistant_item("seeddesk-picture:test", &path.display().to_string()));
    window.mutator.chats[index].chat.invalidate_layout();
    window.draw();
    window.mutator.poll_video_thumbnails();
    window.finish(crate::frontend::headless::Lane::Thumbnails);
    window.draw();
    let miniature = window.mutator.chats[index]
        .chat
        .picture_cache
        .borrow()
        .drawn(&path)
        .expect("the conversation's picture is drawn once the thumbnail lane has decoded it");
    assert_eq!(miniature.height, box_height, "a miniature's box");
    assert_eq!(miniature.image.pixel(0, 0), opaque);
    assert_eq!(
        miniature.image.pixel(0, miniature.image.height - 1),
        backing,
        "a miniature's clear pixel"
    );

    // Opened whole: the filesystem worker decodes it.
    window.draw();
    let (_, _, inlay) = window
        .mutator
        .transcript_inlay_widget(TranscriptInlayKey { block: 0, inlay: 0 })
        .expect("the picture is drawn in its message");
    window.click(middle(inlay));
    window.settle_filesystem();
    let viewer = window
        .mutator
        .picture_viewer
        .as_ref()
        .expect("a press on the miniature opens the picture whole");
    assert_eq!((viewer.image.width, viewer.image.height), (1, 2));
    assert_eq!(viewer.image.pixel(0, 0), opaque);
    assert_eq!(
        viewer.image.pixel(0, 1),
        backing,
        "the whole picture's clear pixel"
    );
}
